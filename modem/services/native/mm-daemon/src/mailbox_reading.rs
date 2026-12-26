// SPDX-License-Identifier: GPL-2.0-or-later
//! Seven short reads per card, after its phone book, one per turn and only
//! while nothing else waits for the modem. The pace is that of the book. Its
//! serial number comes before the book: the choices for a card wait for it.
use super::*;
use a22x_n084_io::SIM_READ;
use a22x_profile_native::Status;

const ANSWER_NS: u64 = 2_000_000_000;
const RESENDS: u8 = 1;
const PAUSE_NS: u64 = 200_000_000;
const RETRY_NS: u64 = 1_000_000_000;

pub(super) struct Reading {
    owner: Binding,
    reader: Reader,
    asked_ns: Option<u64>,
    resent: u8,
    next_ns: u64,
}

impl Reading {
    fn new(owner: Binding, now: u64) -> Self {
        Self {
            owner,
            reader: Reader::default(),
            asked_ns: None,
            resent: 0,
            next_ns: now,
        }
    }

    /// Take the answer of the open read or the end of its wait. True if
    /// the next read may go out now.
    fn step(&mut self, now: u64, reply: Option<&[u8]>) -> bool {
        if let Some(asked) = self.asked_ns {
            if reply.is_none() && now.saturating_sub(asked) < ANSWER_NS {
                return false;
            }
            self.asked_ns = None;
            self.next_ns = now.saturating_add(PAUSE_NS);
            if reply.is_none() && self.resent < RESENDS {
                self.resent += 1;
            } else {
                self.resent = 0;
                self.reader.answer(reply);
            }
        }
        !self.reader.done() && now >= self.next_ns
    }

    fn later(&mut self, now: u64) {
        self.next_ns = self.next_ns.max(now.saturating_add(RETRY_NS));
    }
}

/// Which card is in the slot: one read, asked again once.
struct Serial {
    owner: Binding,
    asked_ns: Option<u64>,
    asks: u8,
    next_ns: u64,
    done: bool,
}

impl Serial {
    fn new(owner: Binding, now: u64) -> Self {
        Self {
            owner,
            asked_ns: None,
            asks: 0,
            next_ns: now,
            done: false,
        }
    }

    /// True if the read may go out now.
    fn step(&mut self, now: u64, answered: bool) -> bool {
        if let Some(asked) = self.asked_ns {
            if !answered && now.saturating_sub(asked) < ANSWER_NS {
                return false;
            }
            self.asked_ns = None;
            self.next_ns = now.saturating_add(PAUSE_NS);
            self.done = answered || self.asks > RESENDS;
        }
        !self.done && now >= self.next_ns
    }
}

/// The open readings of both SIMs. `Books` owns them: the modem keeps one
/// answer slot for SIM files, whoever asked.
#[derive(Default)]
pub(crate) struct Reads([Option<Reading>; 2], [Option<Serial>; 2]);

impl Reads {
    /// When the one open read went out.
    pub(crate) fn asked_ns(&self) -> Option<u64> {
        let serials = self.1.iter().flatten().find_map(|s| s.asked_ns);
        serials.or_else(|| self.0.iter().flatten().find_map(|r| r.asked_ns))
    }

    pub(crate) fn next_ns(&self) -> Option<u64> {
        let serials = self.1.iter().flatten().filter(|s| !s.done);
        let books = self.0.iter().flatten().map(|r| r.next_ns);
        books.chain(serials.map(|s| s.next_ns)).min()
    }

    /// The card has said which one it is, or it does not say.
    pub(crate) fn identified(&self, owner: Binding) -> bool {
        self.1[owner.slot as usize]
            .as_ref()
            .is_some_and(|s| s.owner == owner && s.done)
    }
}

impl Manager<'_> {
    /// Before the book of either card has its next turn.
    pub(crate) fn serial_turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "serial clock")?.boot_ns;
        for slot in Slot::ALL {
            let i = slot as usize;
            let owner = self.backend.line(slot).owner;
            self.books.mail.1[i].take_if(|s| s.owner != owner);
            let ready = owner.generation != 0
                && self.radios[i].is_some_and(|r| r.card == Status::Ready && r.status.unlocked());
            if !ready {
                if let Some(s) = self.books.mail.1[i].as_mut().filter(|s| !s.done) {
                    s.next_ns = s.next_ns.max(now.saturating_add(RETRY_NS));
                }
                continue;
            }
            let open = self.books.mail.1[i].get_or_insert_with(|| Serial::new(owner, now));
            if open.done {
                continue;
            }
            let reply = (open.asked_ns.is_some())
                .then(|| self.work.io().ok()?.access_device()?.file_reply(owner))
                .flatten();
            let Some(reading) = &mut self.books.mail.1[i] else {
                continue;
            };
            let due = reading.step(now, reply.is_some());
            if reading.done {
                let serial = reply.as_deref().and_then(Reader::serial_answer);
                self.card_seen(owner, serial.as_ref());
            } else if due {
                let free = !self.books.busy() && self.books_writer();
                let body = Reader::serial_request().frame(None);
                let sent = free && self.card_read(owner, &body, now);
                if let Some(reading) = &mut self.books.mail.1[i] {
                    if sent {
                        (reading.asked_ns, reading.asks) = (Some(now), reading.asks + 1);
                    } else {
                        reading.next_ns = now.saturating_add(PAUSE_NS);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn mailbox_turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "mailbox clock")?.boot_ns;
        for slot in Slot::ALL {
            let i = slot as usize;
            let owner = self.backend.line(slot).owner;
            self.books.mail.0[i].take_if(|r| r.owner != owner);
            if self.mailboxes.card(owner).is_some() {
                continue;
            }
            let ready = owner.generation != 0
                && self.radios[i].is_some_and(|r| r.card == Status::Ready && r.status.unlocked());
            if !ready {
                if let Some(r) = &mut self.books.mail.0[i] {
                    r.later(now);
                }
                continue;
            }
            if self.books.mail.0[i].is_none() {
                if !self.books.has_read(owner) {
                    continue;
                }
                self.books.mail.0[i] = Some(Reading::new(owner, now));
            }
            let open = self.books.mail.0[i]
                .as_ref()
                .is_some_and(|r| r.asked_ns.is_some());
            let reply = open
                .then(|| self.work.io().ok()?.access_device()?.file_reply(owner))
                .flatten();
            let Some(reading) = &mut self.books.mail.0[i] else {
                continue;
            };
            let due = reading.step(now, reply.as_deref());
            if reading.reader.done() {
                if let Some(done) = self.books.mail.0[i].take() {
                    if let Some(serial) = done.reader.serial() {
                        self.card_seen(owner, Some(serial));
                    }
                    self.mailboxes.keep(owner, done.reader);
                }
                continue;
            }
            if due {
                // The modem keeps one answer slot for the files of both SIMs.
                let free = !self.books.busy() && self.books_writer();
                let sent = free && self.mailbox_read(owner, now);
                if let Some(r) = &mut self.books.mail.0[i] {
                    if sent {
                        r.asked_ns = Some(now);
                    } else {
                        r.later(now);
                    }
                }
            }
        }
        Ok(())
    }

    /// False: nothing was written, look again later.
    fn mailbox_read(&mut self, owner: Binding, now: u64) -> bool {
        let Some(body) = self.books.mail.0[owner.slot as usize]
            .as_ref()
            .and_then(|r| r.reader.request())
            .map(|(request, aid)| request.frame(aid))
        else {
            return false;
        };
        self.card_read(owner, &body, now)
    }

    fn card_read(&mut self, owner: Binding, body: &[u8; SIM_READ], now: u64) -> bool {
        let Ok(serial) = self.work.next_serial() else {
            return false;
        };
        self.work
            .io()
            .and_then(|io| {
                io.confirm_line(owner)?;
                io.file_query(owner, serial, body, now.saturating_add(ANSWER_NS))
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_modem_ends_in_unknown_with_few_paced_reads() {
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let mut books = sim_book::Books::default();
        books.mail.0[0] = Some(Reading::new(owner, 0));
        let (mut now, mut reads) = (0, 0);
        loop {
            let r = books.mail.0[0].as_mut().unwrap();
            let due = r.step(now, None);
            if due {
                r.asked_ns = Some(now);
                reads += 1;
            }
            if r.reader.done() {
                break;
            }
            assert!(!due || books.busy());
            let next = books.deadline_ns().unwrap();
            assert!(next > now, "a turn for now again at {now}");
            now = next;
        }
        // Three files, each asked twice.
        assert_eq!(reads, 6);
        assert!(!books.busy());
        let reader = books.mail.0[0].take().unwrap().reader;
        assert_eq!(reader.into_parts(), (None, CardNumber::Unknown));
    }

    #[test]
    fn a_blocked_path_is_tried_once_a_second() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        let mut r = Reading::new(owner, 0);
        let (mut now, mut tries) = (0, 0);
        while now < 60 * RETRY_NS {
            if r.step(now, None) {
                tries += 1;
                r.later(now);
            }
            assert!(r.next_ns > now);
            now = r.next_ns;
        }
        assert_eq!(tries, 60);
    }
}
