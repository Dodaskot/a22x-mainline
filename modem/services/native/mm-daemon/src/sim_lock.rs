// SPDX-License-Identifier: GPL-2.0-or-later
//! The PIN of either card, the same for both slots: what a person asked for,
//! what the modem has said, and how that ends. Decisions only.
//!
//! One entry of a person is one attempt of the card, never two. A reading may
//! be repeated, a code never: without a clear answer the state of the card is
//! read, and that is all. No code is kept or written down anywhere.
use crate::controls::Secret;
use a22x_telephony::subscription::Slot;

const MS: u64 = 1_000_000;
const SEC: u64 = 1000 * MS;
/// The modem's word about a code. A card takes about a second.
const VERDICT_NS: u64 = 15 * SEC;
/// From its word until the card is open and the line shows it.
const OPENS_NS: u64 = 10 * SEC;
/// Reading the lock after a change, or after no answer.
const CHECK_NS: u64 = 5 * SEC;
const AGAIN_NS: u64 = 1500 * MS;
/// After a wrong code: the card's own report, and the tries left.
const REPORT_NS: u64 = 700 * MS;
/// This modem may not know the question for the tries at all.
const TRIES_NS: u64 = 2 * SEC;
/// A start reads the lock of its card itself, and a reading in between would
/// disturb it.
const QUIET_NS: u64 = 5 * SEC;
const PAUSES: [u64; 3] = [5 * SEC, 30 * SEC, 300 * SEC];

const DONE: u32 = 0x8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    NoReport,
    Absent,
    Ready,
    AsksPin,
    AsksPuk,
    /// No PUK is left. This card never opens again.
    Blocked,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Sent,
    Answered,
    Lost,
}

/// One slot as the module shows it. No row holds anything of the subscriber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    /// Another number for every card and every start of the modem.
    pub(crate) card: u32,
    pub(crate) state: State,
    pub(crate) enabled: Option<bool>,
    pub(crate) pin: Option<u32>,
    pub(crate) puk: Option<u32>,
    serial: u32,
    op: u32,
    phase: Phase,
    code: u32,
}

impl Row {
    fn parse(line: &str, slot: usize) -> Option<Self> {
        let mut fields = line.split(' ');
        let mut next = |name: &str| -> Option<i64> {
            let value = fields.next()?.strip_prefix(name)?.strip_prefix('=')?;
            let number = value.parse::<i64>().ok()?;
            (number.to_string() == value).then_some(number)
        };
        if next("version")? != 1 || next("slot")? != slot as i64 {
            return None;
        }
        let card = u32::try_from(next("card")?).ok()?;
        let state = match next("state")? {
            0 => State::NoReport,
            1 => State::Absent,
            2 => State::Ready,
            3 => State::AsksPin,
            4 => State::AsksPuk,
            5 => State::Blocked,
            6 => State::Other,
            _ => return None,
        };
        let enabled = match next("enabled")? {
            -1 => None,
            0 => Some(false),
            1 => Some(true),
            _ => return None,
        };
        let tries = |n: i64| match n {
            -1 => Some(None),
            0..=15 => Some(Some(n as u32)),
            _ => None,
        };
        let (pin, puk) = (tries(next("pin")?)?, tries(next("puk")?)?);
        let serial = u32::try_from(next("serial")?).ok()?;
        let op = u32::try_from(next("op")?).ok()?;
        let phase = match next("phase")? {
            0 => Phase::Idle,
            1 => Phase::Sent,
            2 => Phase::Answered,
            3 => Phase::Lost,
            _ => return None,
        };
        let code = u32::try_from(next("code")?).ok()?;
        fields.next().is_none().then_some(Self {
            card,
            state,
            enabled,
            pin,
            puk,
            serial,
            op,
            phase,
            code,
        })
    }

    fn answered(&self, serial: u32) -> Option<u32> {
        (self.serial == serial && self.phase == Phase::Answered).then_some(self.code)
    }
}

pub(crate) type Rows = [Row; 2];

pub(crate) fn rows(text: &str) -> Option<Rows> {
    let (one, two) = text.strip_suffix('\n')?.split_once('\n')?;
    Some([Row::parse(one, 0)?, Row::parse(two, 1)?])
}

/// What a person can do with a PIN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    Pin,
    Puk,
    Off,
    On,
    Change,
}

impl Act {
    /// For the journal.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pin => "PIN entry",
            Self::Puk => "PUK entry",
            Self::Off => "PIN off",
            Self::On => "PIN on",
            Self::Change => "PIN change",
        }
    }

    fn op(self) -> u32 {
        match self {
            Self::Pin => 3,
            Self::Puk => 4,
            Self::Off => 5,
            Self::On => 6,
            Self::Change => 7,
        }
    }
}

const GET_LOCK: u32 = 1;
const GET_TRIES: u32 = 2;

/// The request of the module: which card, which command, both codes.
fn frame(slot: Slot, card: u32, op: u32, codes: [Option<&Secret>; 2]) -> Secret {
    let mut raw = vec![0; 36];
    for (i, word) in [1, slot as u32, card, op].into_iter().enumerate() {
        raw[4 * i..][..4].copy_from_slice(&word.to_le_bytes());
    }
    for (i, code) in codes.into_iter().enumerate() {
        if let Some(code) = code {
            raw[16 + i] = code.bytes().len() as u8;
            raw[20 + 8 * i..][..code.bytes().len()].copy_from_slice(code.bytes());
        }
    }
    Secret::raw(raw)
}

/// What became of a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Yes,
    /// Certainly nothing went out: the modem had no time for it.
    Busy,
    /// Certainly nothing went out: another card, or it does not ask for this.
    Gone,
    /// Nobody can tell.
    Doubt,
}

pub(crate) trait Port {
    fn write(&mut self, frame: &[u8]) -> Sent;
}

/// How an entry ended, in the words of ModemManager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Done,
    Wrong,
    NeedsPuk,
    Blocked,
    /// The card or its reader does not work.
    Failure,
    NoCard,
    /// The card has kept its setting although the modem said yes.
    Kept,
    /// The modem has said no in a way without a name, and the card is as it
    /// was before.
    Refused,
    /// It went out, and nobody knows what the card did with it.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Yes,
    No,
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Verdict,
    Opens,
    /// Read the lock after this word of the modem.
    Check {
        said: Said,
        asked: Option<u64>,
    },
    /// The code was refused. wrong: the modem has called it that.
    Tries {
        wrong: bool,
        asked: Option<(u32, u64)>,
    },
}

/// One entry of a person, from the moment it went to the modem.
#[derive(Debug)]
pub(crate) struct Attempt {
    slot: Slot,
    act: Act,
    card: u32,
    serial: u32,
    stage: Stage,
    since: u64,
}

/// Which refusal of the modem has no name yet, for the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Code(u32),
    Silent,
}

impl Attempt {
    pub(crate) fn act(&self) -> Act {
        self.act
    }

    fn turn(&mut self, stage: Stage, now: u64) {
        (self.stage, self.since) = (stage, now);
    }

    fn check(&mut self, said: Said, now: u64) {
        let asked = None;
        self.turn(Stage::Check { said, asked }, now);
    }

    /// open: the line itself shows the card as ready.
    pub(crate) fn step(
        &mut self,
        row: &Row,
        open: bool,
        silent: bool,
        now: u64,
        port: &mut impl Port,
        say: &mut impl FnMut(Word),
    ) -> Option<End> {
        if row.card != self.card {
            // Pulled out with the code on its way.
            return Some(End::Unknown);
        }
        let spent = now.saturating_sub(self.since);
        let opens = matches!(self.act, Act::Pin | Act::Puk);
        match self.stage {
            Stage::Verdict => {
                if opens && row.state == State::Ready {
                    self.turn(Stage::Opens, now);
                    return None;
                }
                let lost = row.serial != self.serial
                    || !matches!(row.phase, Phase::Sent | Phase::Answered)
                    || spent >= VERDICT_NS;
                match row.answered(self.serial) {
                    Some(DONE) if opens => self.turn(Stage::Opens, now),
                    Some(DONE) => self.check(Said::Yes, now),
                    // The numbers of 3GPP TS 27.007, as libsec-ril reads them.
                    Some(16 | 12) => {
                        let asked = None;
                        self.turn(Stage::Tries { wrong: true, asked }, now);
                    }
                    Some(10) => return Some(End::NoCard),
                    Some(13..=15) => return Some(End::Failure),
                    Some(code) => {
                        say(Word::Code(code));
                        if opens {
                            let asked = None;
                            self.turn(
                                Stage::Tries {
                                    wrong: false,
                                    asked,
                                },
                                now,
                            );
                        } else {
                            self.check(Said::No, now);
                        }
                    }
                    None if lost => {
                        say(Word::Silent);
                        self.check(Said::Nothing, now);
                    }
                    None => {}
                }
                None
            }
            Stage::Opens if open || spent >= OPENS_NS => Some(End::Done),
            Stage::Opens => None,
            Stage::Check { said, asked } => {
                match row.state {
                    State::Blocked => return Some(End::Blocked),
                    State::AsksPuk if self.act != Act::Puk => return Some(End::NeedsPuk),
                    State::Ready if opens => return Some(End::Done),
                    State::Ready => {}
                    _ => return Some(End::Unknown),
                }
                if let Some(enabled) = row.enabled {
                    let target = match self.act {
                        Act::On => Some(true),
                        Act::Off => Some(false),
                        _ => None,
                    };
                    return Some(match (target, said) {
                        (Some(target), _) if target == enabled => End::Done,
                        (None, Said::Yes) => End::Done,
                        (Some(_), Said::Yes) => End::Kept,
                        (Some(_), Said::No) => End::Refused,
                        _ => End::Unknown,
                    });
                }
                if spent >= CHECK_NS {
                    // The modem has said yes, only the last look is missing.
                    return Some(if said == Said::Yes && self.act == Act::Change {
                        End::Done
                    } else {
                        End::Unknown
                    });
                }
                if asked.is_none_or(|at| now.saturating_sub(at) >= AGAIN_NS)
                    && ask(self.slot, row, GET_LOCK, port)
                {
                    let asked = Some(now);
                    self.stage = Stage::Check { said, asked };
                }
                None
            }
            Stage::Tries { wrong, asked } => {
                if opens && row.state == State::Ready {
                    self.turn(Stage::Opens, now);
                    return None;
                }
                let wait = match asked {
                    _ if silent || row.pin.is_some() && row.puk.is_some() => false,
                    None => {
                        if ask(self.slot, row, GET_TRIES, port) {
                            let asked = Some((row.serial.wrapping_add(1), now));
                            self.stage = Stage::Tries { wrong, asked };
                        }
                        spent < TRIES_NS
                    }
                    Some((serial, at)) => {
                        row.answered(serial).is_none() && now.saturating_sub(at) < TRIES_NS
                    }
                };
                if wait || spent < REPORT_NS {
                    return None;
                }
                let refused = if wrong { End::Wrong } else { End::Refused };
                Some(match (row.state, self.act) {
                    (State::Blocked, _) => End::Blocked,
                    (State::AsksPuk, Act::Puk) if row.puk == Some(0) => End::Blocked,
                    (State::AsksPuk, Act::Puk) => refused,
                    (State::AsksPuk, _) => End::NeedsPuk,
                    (State::AsksPin | State::Ready, _) if row.pin == Some(0) => End::NeedsPuk,
                    (State::AsksPin | State::Ready, _) => refused,
                    // Neither open nor asking: nobody can tell.
                    _ => End::Unknown,
                })
            }
        }
    }
}

fn ask(slot: Slot, row: &Row, op: u32, port: &mut impl Port) -> bool {
    row.phase != Phase::Sent
        && port.write(frame(slot, row.card, op, [None, None]).bytes()) == Sent::Yes
}

/// Why an entry did not go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Busy(&'static str),
    State(&'static str),
    Blocked,
}

/// A row which fits the act, or the reason why this card cannot take it.
fn fits(row: &Row, act: Act) -> Result<(), Refusal> {
    use Refusal::State as No;
    match (row.state, act) {
        (State::Blocked, _) => Err(Refusal::Blocked),
        (State::AsksPin, Act::Pin) | (State::AsksPuk, Act::Puk) => Ok(()),
        (State::Ready, Act::On) if row.enabled == Some(true) => {
            Err(No("the card asks for its PIN already"))
        }
        (State::Ready, Act::Off) if row.enabled == Some(false) => {
            Err(No("the card does not ask for its PIN"))
        }
        // A card changes its PIN only while it asks for it.
        (State::Ready, Act::Change) if row.enabled == Some(false) => {
            Err(No("the PIN of the card is off"))
        }
        // An unknown setting is no reason: the card itself knows.
        (State::Ready, Act::On | Act::Off | Act::Change) => Ok(()),
        (State::Ready, _) => Err(No("the card is open")),
        (State::AsksPuk, _) => Err(No("the card asks for its PUK")),
        (State::AsksPin, _) => Err(No("the card asks for its PIN")),
        _ => Err(No("no usable card")),
    }
}

/// The readings of one slot which nobody asked for.
#[derive(Default)]
struct Reader {
    seen: Option<(u32, State)>,
    since: u64,
    /// How often the lock of this card was asked for, and when next.
    lock: (usize, u64),
    /// The tries are to be read, and the reading under way.
    due: bool,
    tries: Option<(u32, u64)>,
}

#[derive(Default)]
pub(crate) struct Locks {
    rows: Option<Rows>,
    attempts: [Option<Attempt>; 2],
    readers: [Reader; 2],
    /// This modem does not tell the tries. Not again until the next start.
    silent: bool,
}

impl Locks {
    /// The module knows the PIN of both slots.
    pub(crate) fn known(&self) -> bool {
        self.rows.is_some()
    }

    pub(crate) fn row(&self, slot: Slot) -> Option<&Row> {
        self.rows.as_ref().map(|rows| &rows[slot as usize])
    }

    /// A person waits for the end of an entry.
    pub(crate) fn waiting(&self) -> bool {
        self.attempts.iter().any(Option::is_some)
    }

    /// An answer of the modem is due any moment. Nothing else waits for it.
    pub(crate) fn listening(&self) -> bool {
        self.waiting() || self.readers.iter().any(|r| r.tries.is_some())
    }

    pub(crate) fn observe(&mut self, rows: Option<Rows>) {
        self.rows = rows;
    }

    /// The one write of a code. An error: certainly nothing went out.
    pub(crate) fn begin(
        &mut self,
        slot: Slot,
        act: Act,
        codes: [Option<&Secret>; 2],
        now: u64,
        port: &mut impl Port,
    ) -> Result<(), Refusal> {
        let row = *self.row(slot).ok_or(Refusal::State("no modem"))?;
        if self.attempts[slot as usize].is_some() {
            return Err(Refusal::Busy("another entry is under way"));
        }
        fits(&row, act)?;
        if row.phase == Phase::Sent {
            return Err(Refusal::Busy("the modem still reads this card"));
        }
        let stage = match port.write(frame(slot, row.card, act.op(), codes).bytes()) {
            Sent::Yes => Stage::Verdict,
            Sent::Busy => return Err(Refusal::Busy("the modem has no time for it")),
            Sent::Gone => return Err(Refusal::State("the card has changed")),
            Sent::Doubt => Stage::Check {
                said: Said::Nothing,
                asked: None,
            },
        };
        self.attempts[slot as usize] = Some(Attempt {
            slot,
            act,
            card: row.card,
            serial: row.serial.wrapping_add(1),
            stage,
            since: now,
        });
        Ok(())
    }

    /// One turn of both slots, each by itself. open: this line shows its card
    /// as ready. quiet: nothing of the start of this line is under way.
    pub(crate) fn step(
        &mut self,
        open: [bool; 2],
        quiet: [bool; 2],
        now: u64,
        port: &mut impl Port,
        mut say: impl FnMut(Slot, Option<Act>, Word),
    ) -> [Option<(Act, End)>; 2] {
        let Some(rows) = self.rows else {
            return [None; 2];
        };
        Slot::ALL.map(|slot| {
            let i = slot as usize;
            let row = &rows[i];
            if let Some(attempt) = &mut self.attempts[i] {
                let act = attempt.act();
                let mut told = |word| say(slot, Some(act), word);
                let end = attempt.step(row, open[i], self.silent, now, port, &mut told)?;
                self.attempts[i] = None;
                // As the stock RIL: the tries are read again after any code.
                self.readers[i].seen = None;
                return Some((act, end));
            }
            self.read(slot, row, quiet[i], now, port, &mut say);
            None
        })
    }

    fn read(
        &mut self,
        slot: Slot,
        row: &Row,
        quiet: bool,
        now: u64,
        port: &mut impl Port,
        say: &mut impl FnMut(Slot, Option<Act>, Word),
    ) {
        let r = &mut self.readers[slot as usize];
        if r.seen != Some((row.card, row.state)) {
            if r.seen.is_none_or(|(card, _)| card != row.card) {
                r.lock = (0, now + QUIET_NS);
            }
            *r = Reader {
                seen: Some((row.card, row.state)),
                since: now,
                lock: r.lock,
                due: true,
                tries: None,
            };
        }
        if let Some((serial, at)) = r.tries {
            let answer = row.answered(serial);
            if answer.is_none() && now.saturating_sub(at) < TRIES_NS {
                return;
            }
            r.tries = None;
            // Only a data frame shows the tries, "done" alone has none.
            if row.pin.is_none() {
                self.silent = true;
                say(slot, None, answer.map_or(Word::Silent, Word::Code));
            }
            return;
        }
        let locked = matches!(row.state, State::AsksPin | State::AsksPuk);
        // A locked card has no start which could be disturbed.
        let wait = if locked { REPORT_NS } else { QUIET_NS };
        let due = quiet && now.saturating_sub(r.since) >= wait;
        if r.due && due && (locked || row.state == State::Ready) {
            if self.silent || row.pin.is_some() && row.puk.is_some() {
                r.due = false;
            } else if ask(slot, row, GET_TRIES, port) {
                r.due = false;
                r.tries = Some((row.serial.wrapping_add(1), now));
                return;
            }
        }
        let (count, at) = r.lock;
        if row.state == State::Ready
            && row.enabled.is_none()
            && due
            && now >= at
            && ask(slot, row, GET_LOCK, port)
        {
            r.lock = (count + 1, now + PAUSES[count.min(PAUSES.len() - 1)]);
        }
    }
}

#[cfg(test)]
#[path = "sim_lock_tests.rs"]
pub(crate) mod tests;
