// SPDX-License-Identifier: GPL-2.0-or-later
//! The service provider name and the phone book of each SIM, read once per
//! card through the modem, one file record per turn and only while nothing
//! else waits for the modem. Sim.OperatorName is the name of the card
//! itself; the contacts are only given to `org.a22x.Modem.SimPhonebook.List`
//! of an allowed client. Neither ever reaches the journal.
use super::{carrier, Binding, Manager, Result, Slot};
use crate::bus::{
    modem, phonebook, properties, signal, sim, value, ObjectPath, Props, PHONEBOOK, PROPS, SIM,
};
use crate::sim_files::Reader;
use a22x_carrier_profile::{Found, Profile};
use a22x_profile_native::Status;

/// How long one read may wait for its answer.
const ANSWER_NS: u64 = 2_000_000_000;
/// A read without an answer is sent this many times more.
const RESENDS: u8 = 1;
/// The pause between two reads, so that other work always finds the modem.
/// Longer than the 150 ms a resting service waits: a read does not hold the
/// service at full pace.
const PAUSE_NS: u64 = 200_000_000;
/// A card's reading ends after this many reads or this long, with what it
/// has read: a modem that answers but never lets it finish must not keep
/// the service reading for good.
const MAX_READS: u32 = 600;
const MAX_READ_NS: u64 = 300_000_000_000;
/// The next look when the SIM IO path was busy or not ours to use.
const RETRY_NS: u64 = 1_000_000_000;

struct Reading {
    owner: Binding,
    reader: Reader,
    asked_ns: Option<u64>,
    resent: u8,
    next_ns: u64,
    reads: u32,
    started_ns: u64,
}

/// What one SIM's reading needs at a turn.
#[derive(Debug, PartialEq, Eq)]
enum BookStep {
    Wait,
    /// Send the next read now, if the SIM IO path is free.
    Send,
    /// The card has been read.
    Done,
}

struct Book {
    owner: Binding,
    name: String,
    /// EF_GID1 and EF_GID2.
    groups: [Vec<u8>; 2],
    contacts: Vec<(String, String)>,
    own: Vec<String>,
}

/// The profile of a card and what of it the service follows.
struct Carrier {
    owner: Binding,
    #[cfg_attr(not(test), allow(dead_code))]
    found: Found,
    effective: Profile,
    /// The server which joins two calls, if this operator is known for one.
    conference: Option<String>,
}

/// What a card said about its operator, for the journal and mobile data.
struct Identified {
    lines: Vec<String>,
    access: carrier::Access,
}

#[derive(Default)]
pub(super) struct Books {
    /// The voicemail files, read after the book on the same path.
    pub(super) mail: super::mailbox::Reads,
    reading: [Option<Reading>; 2],
    read: [Option<Book>; 2],
    /// The settings of each card's operator, long before its phone book.
    carriers: [Option<Carrier>; 2],
    revision: [u32; 2],
}

impl Books {
    pub(super) fn busy(&self) -> bool {
        self.mail.asked_ns().is_some()
            || self.reading.iter().flatten().any(|r| r.asked_ns.is_some())
    }

    /// The turn the reader needs next, also when the service rests: the
    /// end of the wait for an answer, or the time of the next read.
    pub(super) fn deadline_ns(&self) -> Option<u64> {
        let rows = self.reading.iter().flatten();
        if self.busy() {
            // Only the answer counts: the other SIM cannot read before it.
            return rows
                .filter_map(|r| r.asked_ns)
                .chain(self.mail.asked_ns())
                .map(|at| at.saturating_add(ANSWER_NS))
                .min();
        }
        rows.map(|r| r.next_ns).chain(self.mail.next_ns()).min()
    }

    /// Whether `slot` may send its next read now. One read at a time for
    /// both SIMs: the modem keeps one answer slot for SIM files.
    fn due(&self, slot: Slot, now: u64) -> bool {
        !self.busy()
            && self.reading[slot as usize]
                .as_ref()
                .is_some_and(|r| r.asked_ns.is_none() && now >= r.next_ns)
    }

    /// One SIM's reading at a turn. `reply` is the answer found for its
    /// open read. Pure: no modem, no bus.
    fn step(&mut self, slot: Slot, now: u64, reply: Option<&[u8]>) -> BookStep {
        let i = slot as usize;
        let Some(r) = self.reading[i].as_mut() else {
            return BookStep::Wait;
        };
        if let Some(asked) = r.asked_ns {
            match reply {
                Some(reply) => {
                    r.reader.answer(Some(reply));
                    r.asked_ns = None;
                    r.resent = 0;
                    r.next_ns = now.saturating_add(PAUSE_NS);
                }
                None if now.saturating_sub(asked) < ANSWER_NS => return BookStep::Wait,
                None => {
                    r.asked_ns = None;
                    if r.resent < RESENDS {
                        r.resent += 1;
                    } else {
                        r.resent = 0;
                        r.reader.answer(None);
                    }
                    r.next_ns = now.saturating_add(PAUSE_NS);
                }
            }
        }
        if r.reads >= MAX_READS || now.saturating_sub(r.started_ns) >= MAX_READ_NS {
            #[cfg(not(test))]
            if !r.reader.done() {
                eprintln!(
                    "a22x-modemd: SIM{} file read ended at its limit after {} reads",
                    slot.number(),
                    r.reads
                );
            }
            // Close every file still open: what was read stays.
            while !r.reader.done() {
                r.reader.answer(None);
            }
        }
        if r.reader.done() {
            return BookStep::Done;
        }
        if self.due(slot, now) {
            BookStep::Send
        } else {
            BookStep::Wait
        }
    }

    /// Offer the ready HOME independently of publishing the completed book.
    fn step_with_home(
        &mut self,
        owner: Binding,
        now: u64,
        reply: Option<&[u8]>,
        known: impl FnOnce([&str; 2]) -> [bool; 2],
    ) -> (BookStep, Option<a22x_profile_service::Home>) {
        let i = owner.slot as usize;
        let Some(reading) = self.reading[i]
            .as_ref()
            .filter(|r| r.owner == owner && owner.generation != 0)
        else {
            return (BookStep::Wait, None);
        };
        // Once EF_AD has settled, the name and contacts cannot refine HOME.
        // Keep the final opportunity in case the catalogue was not ready.
        let was_ad = reading.reader.awaiting_home_length();
        let step = self.step(owner.slot, now, reply);
        let home = self.reading[i]
            .as_ref()
            .filter(|r| step == BookStep::Done || (was_ad && !r.reader.awaiting_home_length()))
            .and_then(|r| {
                // Not before the last opportunity of the catalogue.
                let assumed = || r.reader.assumed_home().filter(|_| step == BookStep::Done);
                r.reader.home(known).or_else(assumed)
            })
            .and_then(|code| a22x_profile_service::Home::new(&code).ok());
        (step, home)
    }

    /// Only an independent card length can narrow a SIM2 catalogue match.
    /// An unanswered EF_AD must not turn a catalogue guess into evidence.
    fn exact_secondary_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if owner.slot != Slot::Two || owner.generation == 0 {
            return None;
        }
        let reading = self.reading[Slot::Two as usize].as_ref()?;
        if reading.owner != owner {
            return None;
        }
        let code = reading.reader.home(|_| [false; 2])?;
        a22x_profile_service::Home::new(&code).ok()
    }

    /// A read went out.
    fn sent(&mut self, slot: Slot, now: u64) {
        if let Some(r) = self.reading[slot as usize].as_mut() {
            r.asked_ns = Some(now);
            r.reads = r.reads.saturating_add(1);
        }
    }

    /// The card is not ready for a moment: its reading waits, it does not
    /// start again. Only another card (see `follow`) drops it.
    fn pause(&mut self, slot: Slot, now: u64) {
        if let Some(r) = self.reading[slot as usize]
            .as_mut()
            .filter(|r| r.asked_ns.is_none())
        {
            r.next_ns = r.next_ns.max(now.saturating_add(RETRY_NS));
        }
    }

    /// The SIM IO path was not free: look again later, not at every turn.
    fn later(&mut self, slot: Slot, now: u64) {
        if let Some(r) = self.reading[slot as usize].as_mut() {
            r.next_ns = now.saturating_add(RETRY_NS);
        }
    }

    pub(super) fn revision(&self, slot: Slot) -> u32 {
        self.revision[slot as usize]
    }

    /// The name of the card of `owner`, empty until it has been read.
    pub(super) fn name(&self, owner: Binding) -> &str {
        self.read[owner.slot as usize]
            .as_ref()
            .filter(|b| b.owner == owner)
            .map_or("", |b| b.name.as_str())
    }

    fn book(&self, owner: Binding) -> Option<&Book> {
        self.read[owner.slot as usize]
            .as_ref()
            .filter(|b| b.owner == owner)
    }

    /// The group identifiers of the card, empty until it has been read.
    pub(super) fn groups(&self, owner: Binding) -> [Vec<u8>; 2] {
        self.book(owner)
            .map(|b| b.groups.clone())
            .unwrap_or_default()
    }

    /// The numbers of the card itself, empty until it has been read.
    pub(super) fn own_numbers(&self, owner: Binding) -> Vec<String> {
        self.book(owner).map(|b| b.own.clone()).unwrap_or_default()
    }

    /// The profile chosen for this very card.
    #[cfg(test)]
    fn carrier(&self, owner: Binding) -> Option<&Found> {
        let carrier = self.carriers[owner.slot as usize].as_ref()?;
        (carrier.owner == owner).then_some(&carrier.found)
    }

    /// The IMS settings in force for this very card. None before it has told
    /// its operator.
    pub(super) fn settings(&self, owner: Binding) -> Option<&Profile> {
        let carrier = self.carriers[owner.slot as usize].as_ref()?;
        (carrier.owner == owner).then_some(&carrier.effective)
    }

    pub(super) fn conference(&self, owner: Binding) -> Option<&str> {
        let carrier = self.carriers[owner.slot as usize].as_ref()?;
        carrier
            .conference
            .as_deref()
            .filter(|_| carrier.owner == owner)
    }

    /// Choose the settings of a card as soon as it has told its operator,
    /// once.
    fn identify(
        &mut self,
        slot: Slot,
        tables: impl FnOnce() -> (carrier::Tables, String),
    ) -> Option<Identified> {
        let i = slot as usize;
        let r = self.reading[i].as_mut().filter(|r| r.reader.identified())?;
        if self.carriers[i]
            .as_ref()
            .is_some_and(|c| c.owner == r.owner)
        {
            return None;
        }
        let (tables, follow) = tables();
        // EF_AD names the length of the MNC. Without it only a network of
        // the tables themselves can settle the two possible lengths.
        let home = r
            .reader
            .home(|codes| codes.map(|code| tables.knows(code)))
            .or_else(|| r.reader.assumed_home());
        let card = carrier::Identity {
            imsi: r.reader.after_home(home.as_ref().map_or(11, String::len)),
            home: home.clone(),
            groups: r.reader.groups(),
            name: r.reader.spn().unwrap_or(""),
        };
        let found = carrier::choose(&tables.profiles, &card);
        let access = carrier::access(&tables.access, &card);
        r.reader.forget_subscriber();
        let effective = carrier::effective(&tables.profiles, &found, &follow);
        let conference = home.and_then(|home| carrier::conference(&found, &follow, &home));
        let lines = carrier::report(slot.number(), &tables.profiles, &found, &effective);
        self.carriers[i] = Some(Carrier {
            owner: r.owner,
            found,
            effective,
            conference,
        });
        Some(Identified { lines, access })
    }

    /// The settings of `slot` still are those of another card.
    fn leaves(&self, slot: Slot, owner: Binding) -> bool {
        self.carriers[slot as usize]
            .as_ref()
            .is_some_and(|c| c.owner != owner)
    }

    /// The emergency numbers of a card whose reading still goes on.
    fn emergency(&self, owner: Binding) -> Option<&[String]> {
        self.reading[owner.slot as usize]
            .as_ref()
            .filter(|r| r.owner == owner)?
            .reader
            .emergency()
    }

    pub(super) fn has_read(&self, owner: Binding) -> bool {
        self.contacts(owner).is_some()
    }

    fn contacts(&self, owner: Binding) -> Option<&[(String, String)]> {
        self.read[owner.slot as usize]
            .as_ref()
            .filter(|b| b.owner == owner)
            .map(|b| b.contacts.as_slice())
    }

    /// Forget a card which is gone or replaced. True if a book went away.
    fn follow(&mut self, slot: Slot, owner: Binding) -> bool {
        let i = slot as usize;
        self.reading[i].take_if(|r| r.owner != owner);
        self.carriers[i].take_if(|c| c.owner != owner);
        if self.read[i].as_ref().is_some_and(|b| b.owner != owner) {
            self.read[i] = None;
            self.revision[i] = self.revision[i].wrapping_add(1);
            return true;
        }
        false
    }

    /// Test only: both cards read, with empty books.
    #[cfg(test)]
    pub(super) fn read_for_test(&mut self, owners: [Binding; 2]) {
        for owner in owners {
            self.reading[owner.slot as usize] = None;
            self.read[owner.slot as usize] = Some(Book {
                owner,
                name: String::new(),
                groups: Default::default(),
                contacts: Vec::new(),
                own: Vec::new(),
            });
        }
    }

    /// Test only: a card which gives one number as its own.
    #[cfg(test)]
    pub(super) fn own_for_test(&mut self, owner: Binding, number: &str) {
        self.read_for_test([owner; 2]);
        if let Some(book) = &mut self.read[owner.slot as usize] {
            book.own = vec![number.to_owned()];
        }
    }

    fn finish(&mut self, slot: Slot) {
        let i = slot as usize;
        if let Some(r) = self.reading[i].take() {
            let name = r.reader.spn().unwrap_or("").to_owned();
            self.read[i] = Some(Book {
                owner: r.owner,
                name,
                groups: r.reader.groups().clone(),
                own: r.reader.own_numbers().to_vec(),
                contacts: r.reader.into_book(),
            });
            self.revision[i] = self.revision[i].wrapping_add(1);
        }
    }
}

impl Manager<'_> {
    pub(super) fn book_changed(&self, slot: Slot) -> Result<()> {
        // A modem which is not exported gets its values with the next
        // InterfacesAdded.
        if self.published_radio(slot).is_none() {
            return Ok(());
        }
        let owner = self.backend.line(slot).owner;
        self.send(
            signal(&phonebook(slot), PROPS, "PropertiesChanged").append3(
                PHONEBOOK,
                properties! {"Revision"=>self.books.revision(slot)},
                Vec::<String>::new(),
            ),
        )?;
        self.send(signal(&modem(slot), PROPS, "PropertiesChanged").append3(
            crate::bus::MODEM,
            properties! {"OwnNumbers"=>self.books.own_numbers(owner)},
            Vec::<String>::new(),
        ))?;
        let [gid1, gid2] = self.books.groups(owner);
        self.send(signal(&sim(slot), PROPS, "PropertiesChanged").append3(
            SIM,
            properties! {"OperatorName"=>self.books.name(owner).to_owned(),"Gid1"=>gid1,"Gid2"=>gid2},
            Vec::<String>::new(),
        ))
    }

    /// The writer may use the modem now. Whether the SIM IO path itself is
    /// free (the module took the last command, no exclusive request in the
    /// journal) is decided by the read itself, which then writes nothing.
    /// No other work of the service has to be idle: a running VoLTE client
    /// or NetworkManager asking again would keep the card unread for good.
    pub(super) fn books_writer(&self) -> bool {
        // Only postpone a new read. Already issued replies and card
        // changes still pass through books_turn on every service turn.
        !self
            .modes
            .as_ref()
            .is_some_and(crate::modes::Controller::reading_or_changing)
            && self
                .policy
                .is_some_and(|p| p.operational() && p.permit_write(self.connection, None))
    }

    /// Hand the access point of a card to mobile data. A failure leaves the
    /// card without one, as before, and never ends the service.
    fn card_apn(
        &mut self,
        slot: Slot,
        apn: Option<a22x_profile_service::CardApn>,
    ) -> Option<(a22x_profile_io::CardUse, Option<String>)> {
        let used = self.data.as_mut()?.card_apn(slot, apn, &mut self.work);
        if used.is_err() {
            crate::note("access point of a SIM not taken over");
        }
        used.ok()
    }

    /// Once per service turn: at most one read or one answer for each SIM.
    pub(super) fn books_turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "book clock")?.boot_ns;
        for slot in Slot::ALL {
            let owner = self.backend.line(slot).owner;
            let left = self.books.leaves(slot, owner);
            if self.books.follow(slot, owner) {
                self.book_changed(slot)?;
            }
            if left {
                // Its access point must not serve the next card.
                self.card_apn(slot, None);
            }
            let ready = owner.generation != 0
                && self.radios[slot as usize]
                    .is_some_and(|r| r.card == Status::Ready && r.status.unlocked());
            let i = slot as usize;
            if self.books.contacts(owner).is_some() {
                self.books.reading[i] = None;
                continue;
            }
            if !ready {
                self.books.pause(slot, now);
                continue;
            }
            if self.books.reading[i].is_none() {
                self.books.reading[i] = Some(Reading {
                    owner,
                    reader: Reader::default(),
                    asked_ns: None,
                    resent: 0,
                    next_ns: now,
                    reads: 0,
                    started_ns: now,
                });
            }
            let asked = self.books.reading[i].as_ref().and_then(|r| r.asked_ns);
            let awaiting_length = self.books.reading[i]
                .as_ref()
                .is_some_and(|r| r.reader.awaiting_home_length());
            let reply = asked
                .and_then(|_| self.work.io().ok())
                .and_then(|io| io.access_device())
                .and_then(|wire| wire.file_reply(owner));
            let data = &mut self.data;
            let (step, home) = self
                .books
                .step_with_home(owner, now, reply.as_deref(), |codes| {
                    data.as_mut()
                        .map_or([false; 2], |d| d.catalogue_knows(codes))
                });
            if let Some(numbers) = self.books.emergency(owner) {
                self.backend.card_emergency(owner, numbers);
            }
            if let (Some(home), Some(data)) = (home, data.as_mut()) {
                data.set_card_home(owner, home);
                if slot == Slot::One {
                    data.sim1_card_home(owner, home);
                }
            }
            if awaiting_length || step == BookStep::Done {
                if let (Some(exact), Some(data)) =
                    (self.books.exact_secondary_home(owner), data.as_mut())
                {
                    data.constrain_secondary_home(owner, exact);
                }
            }
            let policy = self.policy;
            let found = self.books.identify(slot, || {
                let profile = policy.map(|p| &p.profile);
                let tables = carrier::Tables::new(
                    profile.and_then(|p| p.carrier_profiles()),
                    profile.and_then(|p| p.access_points()),
                    crate::sha::digest,
                );
                (
                    tables,
                    profile.map(|p| p.carrier_follow()).unwrap_or_default(),
                )
            });
            if let Some(Identified { mut lines, access }) = found {
                let used = self.card_apn(slot, access.apn.clone());
                lines.extend(
                    used.and_then(|(used, name)| {
                        access.report(slot.number(), used, name.as_deref())
                    }),
                );
                for _line in lines {
                    #[cfg(not(test))]
                    eprintln!("a22x-modemd: {_line}");
                }
            }
            match step {
                BookStep::Wait => continue,
                BookStep::Send => {
                    if self.books_writer() {
                        self.book_read(slot, owner, now)?;
                    } else {
                        self.books.later(slot, now);
                    }
                    continue;
                }
                BookStep::Done => {
                    self.books.finish(slot);
                    crate::note(match slot {
                        Slot::One => "SIM1 name and phone book read",
                        Slot::Two => "SIM2 name and phone book read",
                    });
                    self.book_changed(slot)?;
                }
            }
        }
        Ok(())
    }

    fn book_read(&mut self, slot: Slot, owner: Binding, now: u64) -> Result<()> {
        use a22x_telephony::Error;
        let i = slot as usize;
        let Some(body) = self.books.reading[i]
            .as_ref()
            .and_then(|r| r.reader.request())
            .map(|(request, aid)| request.frame(aid))
        else {
            return Ok(());
        };
        let serial = match self.work.next_serial() {
            Ok(serial) => serial,
            Err(_) => {
                self.books.later(slot, now);
                return Ok(());
            }
        };
        let sent = self.work.io().and_then(|io| {
            io.confirm_line(owner)?;
            io.file_query(owner, serial, &body, now.saturating_add(ANSWER_NS))
        });
        match sent {
            Ok(true) => {
                self.books.sent(slot, now);
                Ok(())
            }
            // Busy, or the snapshot moved: nothing was written.
            Ok(false)
            | Err(Error::InProgress | Error::Stale | Error::Timeout | Error::WrongState) => {
                self.books.later(slot, now);
                Ok(())
            }
            // The port refused a read. The card keeps what was read so far.
            Err(_) => {
                crate::note("SIM file read refused by the modem port");
                if let Some(r) = self.books.reading[i].as_mut() {
                    while !r.reader.done() {
                        r.reader.answer(None);
                    }
                }
                Ok(())
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn books_read_for_test(&mut self) {
        let owners = Slot::ALL.map(|s| self.backend.line(s).owner);
        self.books.read_for_test(owners);
    }

    /// The phone book object of a SIM, while its modem is published.
    pub(super) fn book_object(&self, slot: Slot) -> Option<crate::bus::Interfaces> {
        self.published_radio(slot)?;
        let fields: Props = properties! {
            "Slot"=>u32::from(slot.number()),
            "Modem"=>ObjectPath::from(modem(slot)),
            "Revision"=>self.books.revision(slot)
        };
        Some(crate::bus::Interfaces::from([(PHONEBOOK.into(), fields)]))
    }

    /// `List() -> a(ss)`: name and number of every contact of this SIM.
    pub(super) fn book_list(
        &self,
        slot: Slot,
    ) -> std::result::Result<Vec<(String, String)>, dbus::MethodErr> {
        let owner = self.backend.line(slot).owner;
        Ok(self
            .books
            .contacts(owner)
            .map(<[_]>::to_vec)
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(slot: Slot, generation: u64) -> Binding {
        Binding { slot, generation }
    }

    #[test]
    fn a_book_belongs_to_one_card_and_goes_with_it() {
        let mut books = Books::default();
        let first = owner(Slot::Two, 3);
        books.reading[1] = Some(Reading {
            owner: first,
            reader: Reader::default(),
            asked_ns: Some(1),
            resent: 0,
            next_ns: 0,
            reads: 1,
            started_ns: 0,
        });
        assert!(books.busy());
        assert!(!books.follow(Slot::Two, first));
        // A silent modem still ends the read, with an empty name and book.
        while books.reading[1].as_ref().is_some_and(|r| !r.reader.done()) {
            books.reading[1].as_mut().unwrap().reader.answer(None);
        }
        books.finish(Slot::Two);
        assert_eq!(books.revision(Slot::Two), 1);
        assert_eq!(books.name(first), "");
        assert_eq!(books.contacts(first), Some(&[][..]));
        assert!(!books.busy());
        // Another card in the same holder: nothing of the first one stays.
        let next = owner(Slot::Two, 4);
        assert!(books.follow(Slot::Two, next));
        assert_eq!(books.revision(Slot::Two), 2);
        assert!(books.contacts(next).is_none() && books.contacts(first).is_none());
        assert!(!books.follow(Slot::Two, next));
        assert_eq!(books.revision(Slot::One), 0);
    }

    #[test]
    fn each_card_has_the_settings_of_its_own_operator() {
        use crate::sha::digest;
        let body = format!(
            "a22x-carrier-profiles 1\nbase {}\np One -\np Two -\n\
             r 00101 0 - - - -\nr 00101 1 4d - - -\n",
            a22x_carrier_profile::base(digest)
        );
        let raw = format!("{body}end {}\n", digest(body.as_bytes())).into_bytes();
        let source = || {
            let tables = carrier::Tables::new(Some(Ok(raw.clone())), None, digest);
            (tables, String::new())
        };
        let name = |books: &Books, card| books.carrier(card).map(|f| f.name.to_string());
        // Read a card up to its phone book, which stays open.
        let identify = |books: &mut Books, card: Binding, answers: &[&[u8]]| {
            start(books, card.slot, 0);
            let mut lines = Vec::new();
            for answer in answers {
                assert!(lines.is_empty(), "chosen before the card was known");
                let r = books.reading[card.slot as usize].as_mut().unwrap();
                r.owner = card;
                r.reader.answer(Some(answer));
                lines = books
                    .identify(card.slot, source)
                    .map_or_else(Vec::new, |found| found.lines);
            }
            assert_eq!(lines.len(), 1);
            // Once for each card, without looking at the file again.
            assert!(books.identify(card.slot, || panic!("again")).is_none());
            let reader = &books.reading[card.slot as usize].as_ref().unwrap().reader;
            assert!(!reader.done() && reader.after_home(6).is_empty());
        };
        let mut books = Books::default();
        let first = owner(Slot::One, 1);
        let plain = [MISSING, TEST_NETWORK, LENGTH, MISSING, MISSING, MISSING];
        identify(&mut books, first, &plain);
        assert_eq!(name(&books, first).as_deref(), Some("One"));
        // The other slot, with a virtual operator on the same network.
        let info = [
            0x90, 0, 15, 0, 0, 0, 2, 0x6f, 0x3e, 4, 0, 0, 0, 0, 0, 1, 0, 0,
        ];
        let group = [0x90, 0, 2, 0x4d, 0xff];
        let other = [
            MISSING,
            TEST_NETWORK,
            LENGTH,
            MISSING,
            &info,
            &group,
            MISSING,
        ];
        let second = owner(Slot::Two, 1);
        identify(&mut books, second, &other);
        assert_eq!(name(&books, second).as_deref(), Some("Two"));
        assert_eq!(name(&books, first).as_deref(), Some("One"));
        // The settings outlive the reading, and the groups come with it.
        while let Some(r) = books.reading[1].as_mut().filter(|r| !r.reader.done()) {
            r.reader.answer(None);
        }
        books.finish(Slot::Two);
        assert_eq!(books.groups(second), [vec![0x4d, 0xff], vec![]]);
        assert_eq!(name(&books, second).as_deref(), Some("Two"));
        // Another card in the first holder: nothing of the old one answers
        // for it, and it is matched anew.
        let moved = owner(Slot::One, 2);
        assert!(books.leaves(Slot::One, moved) && !books.leaves(Slot::One, first));
        books.follow(Slot::One, moved);
        assert!(!books.leaves(Slot::One, moved));
        assert!(books.carrier(moved).is_none() && books.carrier(first).is_none());
        identify(&mut books, moved, &other);
        assert_eq!(name(&books, moved).as_deref(), Some("Two"));
    }

    fn start(books: &mut Books, slot: Slot, now: u64) {
        books.reading[slot as usize] = Some(Reading {
            owner: owner(slot, 1),
            reader: Reader::default(),
            asked_ns: None,
            resent: 0,
            next_ns: now,
            reads: 0,
            started_ns: now,
        });
    }

    /// The turns of 30 minutes in which the SIM IO path is never free, as
    /// the service steps them: wake at the deadline, try, back off.
    #[test]
    fn a_blocked_reader_wakes_the_service_once_a_second_at_most() {
        const MINUTES_30: u64 = 1_800_000_000_000;
        let mut books = Books::default();
        start(&mut books, Slot::One, 0);
        start(&mut books, Slot::Two, 0);
        let (mut now, mut wakeups, mut tries) = (0, 0u64, 0u64);
        while now < MINUTES_30 {
            for slot in Slot::ALL {
                if books.due(slot, now) {
                    tries += 1;
                    books.later(slot, now);
                }
            }
            let next = books.deadline_ns().unwrap();
            // Every wait ends in the future: no turn after turn at once.
            assert!(next > now, "deadline {next} not after {now}");
            now = next;
            wakeups += 1;
        }
        assert!(wakeups <= 1_801, "{wakeups} wake-ups");
        assert!(tries <= 2 * 1_801, "{tries} tries");
        // Nothing was asked, nothing keeps the service from resting.
        assert!(!books.busy());
    }

    #[test]
    fn one_read_at_a_time_for_both_sims() {
        let mut books = Books::default();
        start(&mut books, Slot::One, 0);
        start(&mut books, Slot::Two, 0);
        assert!(books.due(Slot::One, 0) && books.due(Slot::Two, 0));
        books.reading[0].as_mut().unwrap().asked_ns = Some(5);
        assert!(books.busy());
        assert!(!books.due(Slot::Two, 10));
        // The deadline is the end of the wait for that answer.
        assert_eq!(books.deadline_ns(), Some(5 + ANSWER_NS));
        books.reading[1].as_mut().unwrap().next_ns = 10 * ANSWER_NS;
        assert_eq!(books.deadline_ns(), Some(5 + ANSWER_NS));
    }

    /// Image el: the reply of a SIM file read does not come (the reply ring
    /// answers EAGAIN or nothing). Ten seconds of that cost a few turns, each
    /// at its own future deadline, and the reading ends once replies come.
    #[test]
    fn a_silent_modem_costs_few_turns_and_the_reading_ends_once_replies_come() {
        const S: u64 = 1_000_000_000;
        let mut books = Books::default();
        start(&mut books, Slot::One, 0);
        let (mut now, mut turns) = (0, 0);
        while now < 10 * S {
            turns += 1;
            match books.step(Slot::One, now, None) {
                BookStep::Send => books.sent(Slot::One, now),
                BookStep::Wait => {}
                BookStep::Done => panic!("a silent modem cannot finish this fast"),
            }
            let next = books.deadline_ns().unwrap();
            assert!(next > now, "a turn for now again at {now}");
            now = next;
        }
        assert!(turns <= 24, "{turns} turns in ten silent seconds");
        // Replies come now: every file is missing on this made-up card.
        let missing = [0x6a, 0x82, 0];
        let mut done = false;
        for _ in 0..200 {
            let reply = books.reading[0]
                .as_ref()
                .and_then(|r| r.asked_ns)
                .map(|_| &missing[..]);
            match books.step(Slot::One, now, reply) {
                BookStep::Send => books.sent(Slot::One, now),
                BookStep::Wait => {}
                BookStep::Done => {
                    books.finish(Slot::One);
                    done = true;
                    break;
                }
            }
            now = books.deadline_ns().unwrap().max(now + 1);
        }
        assert!(done, "the reading never ended");
        assert_eq!(books.revision(Slot::One), 1);
        assert_eq!(books.name(owner(Slot::One, 1)), "");
    }

    /// A card not ready for a moment keeps its reading; only another card
    /// drops it. A modem that never lets it finish ends it at the limit.
    #[test]
    fn a_reading_waits_through_a_moment_and_ends_at_its_limit() {
        let mut books = Books::default();
        start(&mut books, Slot::One, 0);
        books.pause(Slot::One, 0);
        assert!(books.reading[0].is_some());
        assert!(books.deadline_ns().unwrap() >= RETRY_NS);
        let r = books.reading[0].as_mut().unwrap();
        r.reads = MAX_READS;
        assert_eq!(books.step(Slot::One, RETRY_NS, None), BookStep::Done);
        let mut books = Books::default();
        start(&mut books, Slot::Two, 0);
        assert_eq!(books.step(Slot::Two, MAX_READ_NS, None), BookStep::Done);
    }

    // Only the six synthetic network digits used by Reader, no subscriber.
    const TEST_NETWORK: &[u8] = &[0x90, 0, 5, 4, 0, 0x10, 0x10, 0];
    const LENGTH: &[u8] = &[0x90, 0, 4, 0, 0, 0, 2];
    const MISSING: &[u8] = &[0x6a, 0x82, 0];

    fn answer_file(
        books: &mut Books,
        slot: Slot,
        answer: &[u8],
        known: impl FnOnce([&str; 2]) -> [bool; 2],
    ) -> Option<a22x_profile_service::Home> {
        let at = books.deadline_ns().unwrap();
        let card = owner(slot, 1);
        let (step, home) = books.step_with_home(card, at, None, |_| panic!("no answer"));
        assert_eq!(step, BookStep::Send);
        assert!(home.is_none());
        books.sent(slot, at);
        let (step, home) = books.step_with_home(card, at + 1, Some(answer), known);
        assert_eq!(step, BookStep::Wait);
        assert!(!books.busy());
        assert_eq!(books.deadline_ns(), Some(at + 1 + PAUSE_NS));
        home
    }

    fn read_to_ad(books: &mut Books, slot: Slot) {
        start(books, slot, 0);
        for answer in [MISSING, TEST_NETWORK] {
            assert!(answer_file(books, slot, answer, |_| panic!("premature lookup")).is_none());
        }
    }

    #[test]
    fn only_a_current_explicit_length_can_constrain_a_secondary_lookup() {
        let slot = Slot::Two;
        let card = owner(slot, 1);
        for (ad, length) in [
            (MISSING, None),
            (LENGTH, Some(5)),
            (&[0x90, 0, 4, 0, 0, 0, 0xf3], Some(6)),
            (&[0x90, 0, 4, 0, 0, 0, 0xff], None),
        ] {
            let mut books = Books::default();
            read_to_ad(&mut books, slot);
            assert!(books.exact_secondary_home(card).is_none());
            // The catalogue is asked only when the card gives no length, and
            // its silence is no home network.
            let home = answer_file(&mut books, slot, ad, |_| {
                assert!(length.is_none());
                [false; 2]
            });
            assert_eq!(home.map(|h| h.as_str().len()), length);
            assert_eq!(
                books.exact_secondary_home(card).map(|h| h.as_str().len()),
                length
            );
            assert!(books.exact_secondary_home(owner(Slot::One, 1)).is_none());
            assert!(books.exact_secondary_home(owner(slot, 2)).is_none());
            assert_eq!(books.reading[slot as usize].as_ref().unwrap().reads, 3);
            books.follow(slot, owner(slot, 2));
            assert!(books.exact_secondary_home(card).is_none());
        }
    }

    #[test]
    fn the_home_of_each_card_is_ready_before_name_or_contacts() {
        for slot in Slot::ALL {
            let mut books = Books::default();
            let card = owner(slot, 1);
            read_to_ad(&mut books, slot);
            let home = answer_file(&mut books, slot, LENGTH, |_| panic!("card supplied length"));
            assert!(home.is_some_and(|h| h.as_str().len() == 5));
            assert_eq!(books.revision(slot), 0);
            assert!(books.contacts(card).is_none());
            assert!(books.name(card).is_empty());
            assert_eq!(books.reading[slot as usize].as_ref().unwrap().reads, 3);
            // The phone book can take many further reads. No publication
            // of a name, revision or contact is allowed so far.
            let early = books.deadline_ns().unwrap() - PAUSE_NS;
            let info = &[0x90, 0, 9, 0x62, 7, 0x82, 5, 0x42, 0x21, 0, 20, 254];
            let mut empty = [0xffu8; 23];
            empty[..3].copy_from_slice(&[0x90, 0, 20]);
            // No name, group files or emergency numbers, then a full phone book.
            for answer in [MISSING, MISSING, MISSING, MISSING, &info[..]]
                .into_iter()
                .chain(std::iter::repeat_n(&empty[..], 254))
            {
                assert!(answer_file(&mut books, slot, answer, |_| panic!("duplicate")).is_none());
            }
            // Even instant answers leave more than 50 seconds of file pacing.
            assert_eq!(books.reading[slot as usize].as_ref().unwrap().reads, 262);
            assert!(books.deadline_ns().unwrap() - early > 254 * PAUSE_NS);
            assert!(books.contacts(card).is_none());
            assert_eq!(books.revision(slot), 0);
            assert!(!books.follow(slot, owner(slot, 2)));
            assert!(books.reading[slot as usize].is_none());
        }
    }

    #[test]
    fn catalogue_waits_for_the_final_ad_outcome_and_must_be_unambiguous() {
        for mask in 0u8..=3 {
            let mut books = Books::default();
            let slot = Slot::One;
            let card = owner(slot, 1);
            read_to_ad(&mut books, slot);
            let at = books.deadline_ns().unwrap();
            books.sent(slot, at);
            let (_, home) =
                books.step_with_home(card, at + ANSWER_NS, None, |_| panic!("still retrying"));
            assert!(home.is_none());
            assert_eq!(books.reading[0].as_ref().unwrap().resent, 1);
            let at = books.deadline_ns().unwrap();
            books.sent(slot, at);
            let (step, home) = books.step_with_home(card, at + ANSWER_NS, None, |codes| {
                codes.map(|code| mask & (1 << (code.len() - 5)) != 0)
            });
            assert_eq!(step, BookStep::Wait);
            assert_eq!(
                home.map(|h| h.as_str().len()),
                match mask {
                    1 => Some(5),
                    2 => Some(6),
                    _ => None,
                }
            );
            let (_, home) =
                books.step_with_home(card, at + ANSWER_NS + 1, None, |_| panic!("duplicate"));
            assert!(home.is_none());
        }
    }

    #[test]
    fn done_still_consults_a_late_catalogue_for_this_card() {
        let slot = Slot::One;
        let card = owner(slot, 1);
        for available in [true, false] {
            let mut books = Books::default();
            start(&mut books, slot, 0);
            let network = if available { TEST_NETWORK } else { MISSING };
            // No catalogue at EF_AD, no SPN, group files, EF_ECC or DF_TELECOM
            // ADN.
            for answer in [
                MISSING, network, MISSING, MISSING, MISSING, MISSING, MISSING, MISSING, MISSING,
            ] {
                assert!(answer_file(&mut books, slot, answer, |_| [false; 2]).is_none());
            }
            // The card has no number of its own either: this ends its
            // reading, and now the catalogue is ready.
            let at = books.deadline_ns().unwrap();
            books.sent(slot, at);
            let (step, home) = books.step_with_home(card, at + 1, Some(MISSING), |codes| {
                codes.map(|code| code.len() == 6)
            });
            assert_eq!(step, BookStep::Done);
            assert_eq!(home.is_some(), available);
            assert!(home.is_none_or(|h| h.as_str().len() == 6));
            books.finish(slot);
            assert!(books.contacts(card).is_some());
            assert_eq!(books.revision(slot), 1);
        }
    }

    #[test]
    fn late_ad_and_wrong_card_cannot_publish_the_old_network() {
        let mut books = Books::default();
        let slot = Slot::One;
        read_to_ad(&mut books, slot);
        let at = books.deadline_ns().unwrap();
        books.sent(slot, at);
        let other = owner(slot, 2);
        let (_, home) =
            books.step_with_home(other, at + 1, Some(LENGTH), |_| panic!("wrong owner"));
        assert!(home.is_none() && books.busy());
        assert!(!books.follow(slot, other));
        assert!(!books.busy());
        let (_, home) = books.step_with_home(other, at + 2, Some(LENGTH), |_| panic!("removed"));
        assert!(home.is_none() && books.contacts(other).is_none());
    }
}
