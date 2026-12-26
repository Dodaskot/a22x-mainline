// SPDX-License-Identifier: GPL-2.0-or-later
//! The voicemail access number of each line: entered by the user for this
//! card, else named by the card, else the one public number of its home
//! operator. Nothing here dials, and nothing is written to a card or to
//! the network. "No number" and "not known" are two different answers.
use super::*;
use crate::sim_mailbox::{callable, CardNumber, Reader};

#[path = "mailbox_storage.rs"]
mod storage;
use storage::{Disk, Numbers};

type Row = (ObjectPath, u32, u64, &'static str, String, bool);
type Checked<T> = std::result::Result<T, MethodErr>;
const GET: &str = "GetMailboxes";
const SET: &str = "SetMailbox";

pub(super) fn edits(m: &Message) -> bool {
    m.member().as_deref() == Some(SET)
}

pub(super) fn handles(m: &Message) -> bool {
    m.interface().as_deref() == Some(EXT) && (edits(m) || m.member().as_deref() == Some(GET))
}

/// What one card said about itself, only for its own binding.
struct Card {
    owner: Binding,
    /// Its name in the saved list. Without it no number can be kept.
    key: Option<String>,
    number: CardNumber,
}

#[derive(Default)]
pub(super) struct Mailboxes {
    /// Zero: the saved list is unusable, so nothing can be changed.
    revision: u64,
    disk: Option<Disk>,
    saved: Option<Numbers>,
    cards: [Option<Card>; 2],
    shown: Option<[Option<Row>; 2]>,
}

/// The order of the sources. `provider` is asked only when needed.
fn choose<'a>(
    present: bool,
    manual: Option<&str>,
    card: &CardNumber,
    provider: impl FnOnce() -> Option<&'a str>,
) -> (&'static str, String) {
    if let Some(number) = manual {
        return ("manual", number.to_owned());
    }
    if let CardNumber::Number(number) = card {
        return ("card", number.clone());
    }
    match (provider().filter(|n| callable(n, present)), card) {
        (Some(number), _) => ("provider", number.to_owned()),
        (None, CardNumber::None) => ("none", String::new()),
        (None, _) => ("unknown", String::new()),
    }
}

pub(super) fn start(policy: Option<&crate::admission::Admission>) -> Mailboxes {
    let Some(policy) = policy else {
        return Mailboxes::default();
    };
    match Disk::load(&policy.profile) {
        Ok((disk, saved)) => Mailboxes {
            revision: 1,
            disk: Some(disk),
            saved: Some(saved),
            ..Default::default()
        },
        Err(_) => {
            crate::note("saved voicemail numbers unavailable");
            Mailboxes::default()
        }
    }
}

impl Mailboxes {
    fn card(&self, owner: Binding) -> Option<&Card> {
        self.cards[owner.slot as usize]
            .as_ref()
            .filter(|c| c.owner == owner)
    }

    fn keep(&mut self, owner: Binding, reader: Reader) {
        let (iccid, number) = reader.into_parts();
        self.cards[owner.slot as usize] = Some(Card {
            owner,
            key: iccid.and_then(|id| Some(self.saved.as_ref()?.key(&id))),
            number,
        });
    }

    fn editable(&self, owner: Binding) -> Option<&str> {
        (self.revision != 0)
            .then(|| self.card(owner)?.key.as_deref())
            .flatten()
    }
}

impl Manager<'_> {
    fn mailbox_row(&self, slot: Slot) -> Option<Row> {
        let owner = self.authority_binding(slot)?;
        let epoch = self.authority.epoch(slot as usize, owner.generation)?;
        let boxes = &self.mailboxes;
        let card = boxes.card(owner);
        let manual = card
            .and_then(|c| c.key.as_deref())
            .and_then(|key| boxes.saved.as_ref()?.get(key));
        let unread = CardNumber::Unknown;
        let present = a22x_voice_service::card(&self.backend, owner);
        let (source, number) = choose(present, manual, card.map_or(&unread, |c| &c.number), || {
            // Until the card has been read its own number may still come.
            card.and_then(|_| self.provider_mailbox(slot))
        });
        Some((
            sim(slot),
            u32::from(slot.number()),
            epoch,
            source,
            number,
            boxes.editable(owner).is_some(),
        ))
    }

    fn mailbox_rows(&self) -> [Option<Row>; 2] {
        Slot::ALL.map(|slot| self.mailbox_row(slot))
    }

    /// A plain invalidation, like that of the voicemail indication.
    pub(super) fn publish_mailboxes(&mut self) -> Result<()> {
        #[cfg(not(feature = "service"))]
        self.fixture_cards();
        for slot in Slot::ALL {
            let owner = self.backend.line(slot).owner;
            self.mailboxes.cards[slot as usize].take_if(|c| c.owner != owner);
        }
        let rows = self.mailbox_rows();
        if self.mailboxes.shown.as_ref() == Some(&rows) {
            return Ok(());
        }
        let first = self.mailboxes.shown.replace(rows).is_none();
        if first {
            return Ok(());
        }
        self.send(signal(ROOT, EXT, "MailboxesChanged"))
    }

    pub(super) fn mailbox_request(&mut self, request: &Message) -> Reply {
        let member = request.member().ok_or_else(invalid)?;
        if request.path().as_deref() != Some(ROOT)
            || request.destination().as_deref() != Some(self.connection.unique_name().as_ref())
            || request.get_auto_start()
            || !self.owns_mm()
        {
            return Err(failure("WrongState"));
        }
        validate_with(request, EXT, &member, self.methods())?;
        self.mobile_lines_request(request)?;
        if let Some(policy) = self.policy {
            if policy.current(self.connection).is_err()
                || (edits(request) && !policy.permit_write(self.connection, None))
            {
                return Err(failure("Unauthorized"));
            }
        }
        if edits(request) {
            let (path, epoch, revision, number) = request
                .read4::<ObjectPath, u64, u64, &str>()
                .map_err(|_| invalid())?;
            let next = self.set_mailbox(&path, epoch, revision, number)?;
            return Ok(request.method_return().append1(next));
        }
        let rows: HashMap<ObjectPath, Row> = Slot::ALL
            .into_iter()
            .filter_map(|slot| Some((modem(slot), self.mailbox_row(slot)?)))
            .collect();
        Ok(request
            .method_return()
            .append3(1u32, self.mailboxes.revision, rows))
    }

    fn set_mailbox(&mut self, path: &str, epoch: u64, revision: u64, number: &str) -> Checked<u64> {
        let owner = Slot::ALL
            .into_iter()
            .find(|slot| &*modem(*slot) == path)
            .and_then(|slot| self.authority_binding(slot))
            .filter(|owner| self.authority_matches(*owner, epoch))
            .ok_or_else(|| failure("WrongState"))?;
        let present = a22x_voice_service::card(&self.backend, owner);
        if !number.is_empty() && !callable(number, present) {
            return Err(invalid());
        }
        if self.mailboxes.revision == 0 {
            return Err(failure("Failed"));
        }
        if revision != self.mailboxes.revision {
            return Err(failure("WrongState"));
        }
        // Only a card which named itself. A slot is not enough.
        let key = self
            .mailboxes
            .editable(owner)
            .ok_or_else(|| failure("WrongState"))?
            .to_owned();
        let policy = self.policy.ok_or_else(|| failure("Failed"))?;
        let boxes = &mut self.mailboxes;
        let next = revision.checked_add(1).ok_or_else(|| failure("TooMany"))?;
        let (Some(disk), Some(saved)) = (&mut boxes.disk, &mut boxes.saved) else {
            return Err(failure("Failed"));
        };
        let mut after = saved.clone();
        if !after.set(&key, number) {
            return Err(failure("TooMany"));
        }
        if after != *saved && disk.commit(&policy.profile, saved, &after).is_err() {
            // The file may hold either list now. Change nothing more.
            boxes.revision = 0;
            return Err(failure("Failed"));
        }
        *saved = after;
        boxes.revision = next;
        Ok(next)
    }

    /// The private rig has no modem. Its cards answer from a file with
    /// rows "file record reply", in hexadecimal digits.
    #[cfg(not(feature = "service"))]
    fn fixture_cards(&mut self) {
        let Some(policy) = self.policy else { return };
        for slot in Slot::ALL {
            let owner = self.backend.line(slot).owner;
            if owner.generation == 0 || self.mailboxes.card(owner).is_some() {
                continue;
            }
            let name = format!("n084/card{}", slot.number());
            let Ok(text) = std::fs::read_to_string(policy.profile.root.join(name)) else {
                continue;
            };
            let mut reader = Reader::default();
            while let Some((request, _)) = reader.request() {
                let wanted = format!("{:04x} {:02x} ", request.file, request.p1);
                let reply = text
                    .lines()
                    .find_map(|l| l.strip_prefix(&wanted))
                    .unwrap_or("6a8200");
                let bytes: Option<Vec<u8>> = (0..reply.len() / 2)
                    .map(|i| u8::from_str_radix(reply.get(2 * i..2 * i + 2)?, 16).ok())
                    .collect();
                reader.answer(bytes.as_deref());
            }
            self.mailboxes.keep(owner, reader);
        }
    }
}

#[cfg(feature = "service")]
#[path = "mailbox_reading.rs"]
mod reading;
#[cfg(feature = "service")]
pub(super) use reading::Reads;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_source_wins_and_nothing_is_guessed() {
        let number = |n: &str| CardNumber::Number(n.into());
        let row = |s, n: &str| (s, n.to_owned());
        assert_eq!(
            choose(true, Some("1111"), &number("2222"), || panic!("not needed")),
            row("manual", "1111")
        );
        assert_eq!(
            choose(true, None, &number("2222"), || panic!("not needed")),
            row("card", "2222")
        );
        for card in [CardNumber::None, CardNumber::Unknown] {
            assert_eq!(
                choose(true, None, &card, || Some("3333")),
                row("provider", "3333")
            );
        }
        assert_eq!(
            choose(true, None, &CardNumber::None, || None),
            row("none", "")
        );
        assert_eq!(
            choose(true, None, &CardNumber::Unknown, || None),
            row("unknown", "")
        );
        for bad in ["112", "*86", "", "1 23"] {
            assert_eq!(
                choose(true, None, &CardNumber::None, || Some(bad)),
                row("none", "")
            );
        }
    }

    #[test]
    fn a_card_that_did_not_name_itself_keeps_no_number() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 4,
        };
        let other = Binding {
            slot: Slot::Two,
            generation: 5,
        };
        let mut boxes = Mailboxes {
            revision: 1,
            saved: Some(Numbers::new([3; 32])),
            ..Default::default()
        };
        let mut silent = Reader::default();
        while !silent.done() {
            silent.answer(None);
        }
        boxes.keep(owner, silent);
        assert!(boxes.card(owner).is_some() && boxes.editable(owner).is_none());
        let mut named = Reader::default();
        let card = [0x90, 0, 10, 0x98, 1, 16, 50, 84, 118, 152, 16, 50, 0xf4];
        for reply in [None, Some(&card[..]), None] {
            named.answer(reply);
        }
        boxes.keep(owner, named);
        assert!(boxes.editable(owner).is_some());
        assert!(boxes.editable(other).is_none());
        boxes.revision = 0;
        assert!(boxes.editable(owner).is_none());
    }

    #[test]
    fn the_contract_is_private_and_versioned() {
        let get = Message::new_method_call(MM, ROOT, EXT, GET).unwrap();
        let set = Message::new_method_call(MM, ROOT, EXT, SET)
            .unwrap()
            .append3(modem(Slot::One), 1u64, 1u64)
            .append1("3311");
        for (m, edit) in [(&get, false), (&set, true)] {
            assert!(handles(m) && Manager::sensitive(m));
            assert_eq!((edits(m), Manager::mutating(m)), (edit, edit));
            assert!(validate_with(m, EXT, &m.member().unwrap(), methods).is_ok());
        }
        assert!(validate_with(&get.append1(1u32), EXT, GET, methods).is_err());
        assert!(signals(EXT).contains(&("MailboxesChanged", "")));
    }
}
