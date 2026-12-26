//! A call for help on a slot without a usable card, on the bench of the
//! outgoing calls. The peer socket is the modem. Model only.
use super::*;
use crate::source::{Lines, Publication, Witness};
use a22x_profile_native::Status;

const OM: &str = "org.freedesktop.DBus.ObjectManager";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const RUN: u64 = 41_333_789_012;
const NONE: [u8; 0] = [];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Card {
    None,
    Pin,
    Puk,
}

/// For the PIN and the PUK of the card in this slot; the other one is empty.
fn without(slot: Slot, card: Card) -> Lines {
    let mut lines = startup_tests::ready();
    lines[1 - slot as usize] = None;
    let line = lines[slot as usize].as_mut().unwrap();
    let (state, status, unlock) = match card {
        Card::None => unreachable!("see `Publication::empty`"),
        Card::Pin => (LineState::Pin, Status::Pin, 2),
        Card::Puk => (LineState::Puk, Status::Puk, 4),
    };
    (line.status, line.card, line.unlock) = (state, status, unlock);
    other_card(&mut line.owner);
    (line.registration, line.access, line.packet) = (0, 0, 0);
    (line.packet_code, line.circuit) = (None, false);
    lines
}

fn other_card(owner: &mut Witness) {
    match owner {
        Witness::Primary(event) => *event += 1,
        Witness::Secondary(card) => {
            card.serial += 1;
            card.card.card_event += 1;
        }
    }
}

/// The same card after its PIN.
fn unlocked(slot: Slot) -> Lines {
    let mut lines = startup_tests::ready();
    lines[1 - slot as usize] = None;
    let line = lines[slot as usize].as_mut().unwrap();
    other_card(&mut line.owner);
    other_card(&mut line.owner);
    lines
}

/// Both slots are empty for long enough, and flight mode is long over.
fn settle(t: &mut Bench<'_>) -> Result<()> {
    t.turn()?;
    t.m.help_turn()?;
    t.m.help_aged();
    t.m.outgoing.radio_ns = Some(1);
    t.m.help_turn()?;
    t.turn()
}

fn offered(t: &mut Bench<'_>, slot: Slot) -> Result<Option<bool>> {
    let serial = t.send(Message::new_method_call(MM, ROOT, OM, "GetManagedObjects")?)?;
    let all: super::super::super::Managed = t.reply(serial)?.unwrap()?.read1()?;
    Ok(all.get(&modem(slot)).and_then(|o| {
        let only = o.get(VOICE)?.get("EmergencyOnly")?;
        only.0.as_u64().map(|v| v == 1)
    }))
}

fn ask(t: &mut Bench<'_>, slot: Slot, to: &str) -> Result<std::result::Result<Message, String>> {
    let mut number = dbus::arg::PropMap::new();
    number.insert(
        "number".into(),
        dbus::arg::Variant(Box::new(to.to_string())),
    );
    let request = Message::new_method_call(MM, modem(slot), VOICE, "CreateCall")?;
    let serial = t.send(request.append1(number))?;
    Ok(t.reply(serial)?.ok_or("no answer")?)
}

/// The other end of the socket: what the modem says about the call.
struct Modem {
    owner: Binding,
    sequence: u32,
}

impl Modem {
    fn event(&self, t: &mut Bench<'_>, tag: u64, command: u16, kind: u8, data: &[u8]) {
        let event = crate::transport::Event {
            sec: None,
            owner: self.owner,
            tag,
            kind,
            command,
            sequence: self.sequence,
            stamp_ms: 1,
            data: data.to_vec(),
        };
        t.m.work.event(&mut t.m.backend, event).unwrap();
    }
    /// The driver has taken the last command.
    fn takes(&self, t: &mut Bench<'_>) {
        let (attempt, _) = t.m.work.call_attempt().unwrap();
        self.event(t, attempt.tag, 0, 1, &[]);
    }
    /// One outgoing call in this state, or none.
    fn lists(&mut self, t: &mut Bench<'_>, state: Option<u8>) {
        let mut row = vec![u8::from(state.is_some())];
        if let Some(state) = state {
            row.extend([0, 0, 1, 1, state, 0, 3, 0]);
            row.extend(b"112");
        }
        self.sequence += 1;
        self.event(t, 0, 0x0206, 2, &row);
    }
}

/// From the button to the conversation.
fn talk(t: &mut Bench<'_>, slot: Slot, sequence: u32) -> Result<(Id, Modem)> {
    let id = t.create_to(slot, "112")?;
    assert!(t.before.iter().any(|m| m == "CallAdded"));
    let serial = t.call(id, "Start")?;
    assert_eq!(ops(t), [9]);
    let mut modem = Modem {
        owner: t.m.backend.line(slot).owner,
        sequence,
    };
    modem.takes(t);
    let _ = t.reply(serial)?;
    for (state, seen) in [
        (3, CallState::Dialing),
        (4, CallState::Alerting),
        (1, CallState::Active),
    ] {
        modem.lists(t, Some(state));
        t.turn()?;
        let now = t.state(id);
        assert!(
            matches!(now, State::Call(s, _) if s == seen),
            "{state} {now:?}"
        );
    }
    Ok((id, modem))
}

fn each(check: impl Fn(&mut Bench<'_>, Slot, Card) -> Result<()>) -> Result<()> {
    for card in [Card::Pin, Card::Puk, Card::None] {
        bench(|t, slot| {
            if card == Card::None {
                // Only the first modem is there without any card.
                if slot == Slot::Two {
                    return Ok(());
                }
                t.m.update(Publication::empty(RUN), true)?;
            } else {
                t.m.update(without(slot, card), true)?;
            }
            settle(t)?;
            check(t, slot, card)
        })?;
    }
    Ok(())
}

#[test]
fn it_is_an_ordinary_call_with_sound_and_an_end() -> Result<()> {
    each(|t, slot, card| {
        assert_eq!(offered(t, slot)?, Some(true), "{card:?}");
        for to in ["0000001", "+112", "1120", ""] {
            assert!(ask(t, slot, to)?.is_err(), "{to}");
            assert!(!t.m.backend.helps(t.m.backend.line(slot).owner));
        }
        // Without a card more numbers count.
        assert_eq!(ask(t, slot, "118")?.is_ok(), card == Card::None);
        if let Some(call) = t.m.work.untouched_draft(&t.m.backend) {
            t.m.end_draft(call)?;
            t.turn()?;
        }
        let (id, mut modem) = talk(t, slot, 0)?;
        // The sound follows this very list, and the phone stays awake for it.
        let rows = t.m.work.voice.audio_roster(&t.m.backend).unwrap();
        assert_eq!(rows.owner, Some(modem.owner));
        assert_eq!(rows.calls().list[0].id, id);
        assert!(!t.m.work.no_foreground_call(&t.m.backend));
        assert!(ask(t, slot, "112")?.is_err(), "one call");
        let serial = t.call(id, "Hangup")?;
        assert_eq!(ops(t), [3]);
        modem.takes(t);
        modem.lists(t, None);
        t.turn()?;
        let _ = t.reply(serial)?;
        assert!(matches!(t.state(id), State::Call(CallState::Ended, _)));
        assert!(t.m.work.no_foreground_call(&t.m.backend));
        // And a second one after it.
        talk(t, slot, modem.sequence)?;
        Ok(())
    })
}

#[test]
fn a_card_which_becomes_ready_waits_for_the_end_of_the_call() -> Result<()> {
    each(|t, slot, card| {
        let (id, mut modem) = talk(t, slot, 0)?;
        for _ in 0..3 {
            t.m.update(unlocked(slot), true)?;
            t.m.help_turn()?;
            t.turn()?;
            assert!(matches!(t.state(id), State::Call(CallState::Active, _)));
            assert_eq!(t.m.backend.line(slot).owner, modem.owner);
        }
        // The end reaches the modem.
        let serial = t.call(id, "Hangup")?;
        assert_eq!(ops(t), [3], "{card:?}");
        modem.takes(t);
        modem.lists(t, None);
        t.turn()?;
        let _ = t.reply(serial)?;
        t.m.update(unlocked(slot), true)?;
        t.m.help_turn()?;
        t.turn()?;
        assert!(t.m.backend.object(id).is_err(), "nothing is left behind");
        assert!(t.m.backend.line(slot).state.registered());
        assert_eq!(offered(t, slot)?, Some(false));
        // The next 112 goes the way of the registered line.
        let id = t.create_to(slot, "112")?;
        t.call(id, "Start")?;
        assert_eq!(ops(t), [1]);
        Ok(())
    })
}

/// A client takes the old Voice away before it meets the one of the card.
#[test]
fn the_offer_ends_before_the_modem_of_the_card_comes() -> Result<()> {
    each(|t, slot, card| {
        // The signals of the bench itself are read here.
        let _ = offered(t, slot)?;
        t.m.update(unlocked(slot), true)?;
        t.m.help_turn()?;
        let _ = offered(t, slot)?;
        // First this Voice, then the whole old modem, then the new one. And
        // nothing is taken away behind it.
        let news: Vec<_> = (t.before.iter())
            .filter(|m| m.starts_with("Interfaces"))
            .collect();
        // The bare modem without a card changes in its place.
        let whole = usize::from(card != Card::None);
        let mut order = vec!["InterfacesRemoved"; 1 + whole];
        order.push("InterfacesAdded");
        assert_eq!(news, order, "{card:?}");
        Ok(())
    })
}

#[test]
fn a_start_with_cards_never_offers_it() -> Result<()> {
    bench(|t, slot| {
        // The cards are read one after the other.
        t.m.update(Publication::empty(RUN), true)?;
        for _ in 0..3 {
            t.m.help_turn()?;
            assert_eq!(offered(t, slot)?, None);
        }
        t.m.update(unlocked(slot), true)?;
        t.m.help_turn()?;
        t.m.help_aged();
        t.m.help_turn()?;
        assert_eq!(offered(t, slot)?, Some(false));
        assert!(ask(t, slot, "112")?.is_ok(), "the ordinary line");
        Ok(())
    })
}

#[test]
fn a_stranger_and_a_lost_name_open_nothing() -> Result<()> {
    each(|t, slot, _| {
        let own = std::mem::replace(&mut t.m.uid, u32::MAX);
        assert!(ask(t, slot, "112")?.is_err());
        assert!(!t.m.backend.helps(t.m.backend.line(slot).owner));
        t.m.uid = own;
        assert_eq!(ops(t), NONE);
        Ok(())
    })
}

/// The other card gets its PIN in the middle of the conversation. This one
/// keeps its modem in Calls, and with it the button to hang up.
#[test]
fn the_other_card_takes_nothing_from_the_conversation() -> Result<()> {
    each(|t, slot, card| {
        let (id, mut modem) = talk(t, slot, 0)?;
        let other = Slot::ALL[1 - slot as usize];
        let _ = offered(t, slot)?;
        for _ in 0..3 {
            let mut lines = unlocked(other);
            lines[slot as usize] = match card {
                Card::None => None,
                _ => without(slot, card)[slot as usize],
            };
            t.m.update(lines, true)?;
            t.m.help_turn()?;
            t.turn()?;
            assert_eq!(offered(t, slot)?, Some(true), "{card:?}");
            assert!(!t.before.iter().any(|m| m == "InterfacesRemoved"));
            assert!(matches!(t.state(id), State::Call(CallState::Active, _)));
        }
        let serial = t.call(id, "Hangup")?;
        assert_eq!(ops(t), [3]);
        modem.takes(t);
        modem.lists(t, None);
        t.turn()?;
        let _ = t.reply(serial)?;
        t.m.help_turn()?;
        assert_eq!(offered(t, slot)?, None, "the other line is the way now");
        t.create_to(other, "112")?;
        Ok(())
    })
}

/// Nothing was dialed yet: the line of the card is the better way.
#[test]
fn a_draft_does_not_hold_the_card_back() -> Result<()> {
    each(|t, slot, _| {
        let id = t.create_to(slot, "112")?;
        t.m.update(unlocked(slot), true)?;
        t.m.help_turn()?;
        t.turn()?;
        assert!(t.m.backend.object(id).is_err());
        assert_eq!(offered(t, slot)?, Some(false));
        let id = t.create_to(slot, "112")?;
        t.call(id, "Start")?;
        assert_eq!(ops(t), [1]);
        Ok(())
    })
}
