// SPDX-License-Identifier: GPL-2.0-or-later
//! The real manager on a private bus, with two cards in memory: what a
//! program sees of the PIN of either SIM, with every state of the other slot.
use super::*;
pub(in crate::service) use crate::sim_lock::tests::Modem;
use crate::{
    admission::Admission,
    bus::{modem, sim, MODEM, SIM},
    engine::Work,
    mm_wait,
    service::line_status::lab::Bench,
    sim_lock::tests::{Card, RIGHT, UNBLOCK},
    source::Witness,
    startup_tests::{ready, Fixture},
};
use a22x_profile_native::Status;
use a22x_telephony::{backend::Backend, subscription::LineState};
use dbus::{blocking::Connection, channel::Sender, MessageType};
use std::{collections::HashMap, time::Duration};

impl Lane for Modem {
    fn text(&self) -> Option<String> {
        Some(Modem::text(self))
    }
    fn put(&mut self, frame: &[u8]) -> Sent {
        self.take(frame)
    }
}

const STATES: [State; 4] = [State::Ready, State::AsksPin, State::AsksPuk, State::Blocked];

/// The line of this card, as `source` makes it from the same report.
fn line(slot: Slot, card: &Card, change: u32) -> Radio {
    let mut radio = ready()[slot as usize].unwrap();
    match &mut radio.owner {
        Witness::Primary(event) => *event += change,
        Witness::Secondary(g) => {
            g.serial += u64::from(change);
            g.card.card_event += u64::from(change);
        }
    }
    let (state, unlock, status) = match card.state() {
        State::AsksPin => (LineState::Pin, PIN, Status::Pin),
        State::AsksPuk => (LineState::Puk, PUK, Status::Puk),
        State::Blocked => (LineState::Pin, 0, Status::Blocked),
        _ => return radio,
    };
    (radio.status, radio.unlock, radio.card) = (state, unlock, status);
    (radio.registration, radio.access, radio.packet) = (4, 0, 0);
    (radio.packet_code, radio.circuit) = (None, false);
    radio
}

/// Real IMS clients of the lines, with the network behind them.
pub(crate) trait Clients {
    /// Give this manager the clients, or take them back.
    fn change_places(&mut self, work: &mut Work, core: &mut Backend);
    /// One turn of theirs. Fails when a registered one is no longer so.
    fn step(&mut self);
}

struct Test<'a> {
    clients: Option<&'a mut dyn Clients>,
    b: Bench<'a>,
    bus: &'a Connection,
    owner: String,
    /// None: not told yet, not even that the slot is empty.
    shown: [Option<Option<(u32, State)>>; 2],
    changes: u32,
    /// Signals since the last look, by object path, in order.
    signals: Vec<(String, Vec<String>)>,
}

fn with(states: [Option<State>; 2], run: impl FnOnce(&mut Test<'_>)) {
    with_clients(states, None, run)
}

fn with_clients(
    states: [Option<State>; 2],
    mut clients: Option<&mut dyn Clients>,
    run: impl FnOnce(&mut Test<'_>),
) {
    let bus = Fixture::new().unwrap();
    let policy = Admission::bench();
    bus.observer.add_match_no_cb("type='signal'").unwrap();
    let mut b = Bench::new(&bus.owner, &policy).unwrap();
    b.m.sim_locks.lab = Some(Modem::new(states));
    let mut shown = [None; 2];
    if let Some(clients) = &mut clients {
        clients.change_places(&mut b.m.work, &mut b.m.backend);
        // The line of a client is there already, and stays the same one.
        for slot in Slot::ALL {
            let i = slot as usize;
            let number = b.m.sim_locks.lab.as_ref().unwrap().rows[i].card;
            shown[i] = (states[i] == Some(State::Ready)).then_some(Some((number, State::Ready)));
        }
    }
    let mut t = Test {
        clients: clients.as_mut().map(|c| &mut **c as _),
        b,
        bus: &bus.observer,
        owner: bus.owner.unique_name().to_string(),
        shown,
        changes: 1,
        signals: vec![],
    };
    t.pass(400);
    t.signals.clear();
    for slot in Slot::ALL {
        let line = t.b.m.sim_evidence(slot).is_some();
        assert_eq!(line, states[slot as usize].is_some());
    }
    run(&mut t);
    let m = &mut t.b.m;
    if let Some(clients) = &mut t.clients {
        clients.change_places(&mut m.work, &mut m.backend);
    }
}

/// Live 25.12.2026: no PIN could be set while VoLTE was registered, which is
/// always. Every act on either open card, both with a real client.
pub(crate) fn every_act_beside(clients: &mut dyn Clients) {
    with_clients([Some(State::Ready); 2], Some(clients), |t| {
        for slot in Slot::ALL {
            open_acts(t, slot);
        }
    });
}

/// The other card is registered while this one asks for its PIN or PUK.
pub(crate) fn opens_beside(slot: Slot, state: State, clients: &mut dyn Clients) {
    let peer = Slot::ALL[1 - slot as usize];
    let mut states = [Some(State::Ready); 2];
    states[slot as usize] = Some(state);
    with_clients(states, Some(clients), |t| {
        let line = t.b.m.backend.line(peer);
        assert!(!t.b.m.work.profile_idle(&t.b.m.backend));
        let (act, code) = match state {
            State::AsksPin => (Act::Pin, RIGHT),
            _ => (Act::Puk, UNBLOCK),
        };
        let wrong = Err("MobileEquipment.IncorrectPassword".into());
        assert_eq!(t.act(slot, act, "00000000"), wrong);
        assert_eq!(t.act(slot, act, code), Ok(()));
        assert_eq!(t.modem().codes(), 2);
        t.pass(300);
        assert_eq!(t.seen(slot).0, READY);
        assert_eq!(t.b.m.backend.line(peer), line);
        t.untouched(peer);
    });
}

fn open_acts(t: &mut Test<'_>, slot: Slot) {
    let lines = Slot::ALL.map(|s| t.b.m.backend.line(s));
    t.known(slot);
    t.signals.clear();
    for (act, code, end) in [
        (Act::On, "0000", Err("MobileEquipment.IncorrectPassword")),
        (Act::On, RIGHT, Ok(Some(true))),
        (Act::Change, RIGHT, Ok(Some(true))),
        (Act::Off, "1357", Ok(Some(false))),
    ] {
        // What refused all of them until then.
        assert!(!t.b.m.work.profile_idle(&t.b.m.backend));
        let sent = t.modem().codes();
        assert_eq!(t.act(slot, act, code), end.map(drop).map_err(str::to_owned));
        assert_eq!(t.modem().codes(), sent + 1, "{act:?}");
        if let Ok(on) = end {
            assert_eq!(t.told(slot), on, "{act:?}");
        }
        t.pass(100);
        // The same lines: neither their clients nor their data start anew.
        assert_eq!(Slot::ALL.map(|s| t.b.m.backend.line(s)), lines);
        t.untouched(Slot::ALL[1 - slot as usize]);
    }
}

impl Test<'_> {
    fn modem(&mut self) -> &mut Modem {
        self.b.m.sim_locks.lab.as_mut().unwrap()
    }

    /// The lines follow the cards, as they do in the phone.
    fn follow(&mut self) {
        if self.b.m.sim_locks.lab.is_none() {
            return;
        }
        let next = Slot::ALL.map(|slot| {
            let i = slot as usize;
            let number = self.modem().rows[i].card;
            self.modem().cards[i].clone().map(|card| (number, card))
        });
        for slot in Slot::ALL {
            let i = slot as usize;
            let state = next[i].as_ref().map(|(n, card)| (*n, card.state()));
            if self.shown[i] == Some(state) {
                continue;
            }
            self.shown[i] = Some(state);
            self.changes += 1;
            let changes = self.changes;
            let radio = next[i].as_ref().map(|(_, card)| line(slot, card, changes));
            self.b.lines(|l| l[i] = radio).unwrap();
        }
    }

    fn turn(&mut self, wait: Option<u32>) -> Option<Message> {
        self.follow();
        if let Some(clients) = &mut self.clients {
            let m = &mut self.b.m;
            clients.change_places(&mut m.work, &mut m.backend);
            clients.step();
            clients.change_places(&mut m.work, &mut m.backend);
        }
        self.b.serve(Duration::from_millis(5)).unwrap();
        self.bus.channel().read_write(Some(Duration::ZERO)).unwrap();
        while let Some(m) = self.bus.channel().pop_message() {
            if wait.is_some() && m.get_reply_serial() == wait {
                return Some(m);
            }
            if m.msg_type() == MessageType::Signal && m.sender().as_deref() == Some(&*self.owner) {
                let path = m.path().unwrap().to_string();
                let mut names = vec![m.member().unwrap().to_string()];
                if let Ok((_, fields)) = m.read2::<&str, dbus::arg::PropMap>() {
                    names.extend(fields.keys().cloned());
                }
                self.signals.push((path, names));
            }
        }
        None
    }

    fn pass(&mut self, ms: u64) {
        let until = mm_wait::Deadline::after(|| Duration::from_millis(ms)).unwrap();
        while !until.due().unwrap() {
            assert!(self.turn(None).is_none());
        }
    }

    fn ask(&mut self, m: Message) -> std::result::Result<Message, String> {
        let serial = self.bus.send(m).unwrap();
        self.bus.channel().flush();
        for _ in 0..4000 {
            if let Some(mut reply) = self.turn(Some(serial)) {
                return match reply.msg_type() {
                    MessageType::MethodReturn => Ok(reply),
                    _ => {
                        let error = reply.as_result().unwrap_err();
                        let name = error.name().unwrap();
                        let short = name.rsplit_once(".Error.").map_or(name, |(_, n)| n);
                        Err(short.to_owned())
                    }
                };
            }
        }
        panic!("no reply")
    }

    fn call(&self, slot: Slot, method: &str) -> Message {
        Message::new_method_call(&*self.owner, &*sim(slot), SIM, method).unwrap()
    }

    fn act(&mut self, slot: Slot, act: Act, first: &str) -> std::result::Result<(), String> {
        let m = match act {
            Act::Pin => self.call(slot, "SendPin").append1(first),
            Act::Puk => self.call(slot, "SendPuk").append2(first, RIGHT),
            Act::On => self.call(slot, "EnablePin").append2(first, true),
            Act::Off => self.call(slot, "EnablePin").append2(first, false),
            Act::Change => self.call(slot, "ChangePin").append2(first, "1357"),
        };
        self.ask(m).map(drop)
    }

    /// UnlockRequired, the tries by lock, and whether the PIN is on.
    fn seen(&mut self, slot: Slot) -> (u32, HashMap<u32, u32>, bool) {
        let get = Message::new_method_call(
            &*self.owner,
            &*modem(slot),
            "org.freedesktop.DBus.Properties",
            "GetAll",
        )
        .unwrap();
        let all = self.ask(get.append1(MODEM)).unwrap();
        let all: dbus::arg::PropMap = all.read1().unwrap();
        let get = Message::new_method_call(
            &*self.owner,
            &*modem(slot),
            "org.freedesktop.DBus.Properties",
            "Get",
        )
        .unwrap()
        .append2(crate::bus::REG, "EnabledFacilityLocks");
        let mask = self.ask(get).unwrap();
        let mask: dbus::arg::Variant<u32> = mask.read1().unwrap();
        let unlock = dbus::arg::prop_cast::<u32>(&all, "UnlockRequired").unwrap();
        let list: Vec<u32> = all["UnlockRetries"]
            .0
            .as_iter()
            .unwrap()
            .map(|n| u32::try_from(n.as_u64().unwrap()).unwrap())
            .collect();
        let tries = list.chunks(2).map(|pair| (pair[0], pair[1])).collect();
        (*unlock, tries, mask.0 & 1 == 1)
    }

    /// `pin_enabled` of an open line.
    fn told(&mut self, slot: Slot) -> Option<bool> {
        let m = Message::new_method_call(
            &*self.owner,
            crate::bus::ROOT,
            crate::bus::EXT,
            "GetLineStatus",
        )
        .unwrap();
        type Rows =
            HashMap<dbus::Path<'static>, (dbus::Path<'static>, u32, u64, dbus::arg::PropMap)>;
        let (_, rows): (u32, Rows) = self.ask(m).unwrap().read2().unwrap();
        let (.., fields) = rows.get(&modem(slot))?;
        dbus::arg::prop_cast::<bool>(fields, "pin_enabled").copied()
    }

    fn known(&mut self, slot: Slot) {
        // The usual reading of a start, without its five quiet seconds.
        let on = self.modem().cards[slot as usize].as_ref().map(|c| c.on);
        self.modem().rows[slot as usize].enabled = on;
        self.pass(400);
    }

    fn tried(&mut self) -> [u32; 2] {
        let cards = &self.modem().cards;
        [0, 1].map(|i| cards[i].as_ref().map_or(0, |c| c.tried))
    }

    /// Nothing about the other line has moved. That its own tries were read
    /// meanwhile is no change of the line.
    fn untouched(&mut self, slot: Slot) {
        let (path, card) = (modem(slot).to_string(), sim(slot).to_string());
        let read = ["PropertiesChanged", "UnlockRetries"];
        let moved = self
            .signals
            .iter()
            .find(|(at, names)| (*at == path || *at == card) && *names != read);
        assert_eq!(moved, None);
    }
}

/// Two cards, one in either slot, or none, each free, with its PIN, its PUK,
/// or blocked: every act of a person on every present card.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn every_card_opens_by_itself_with_every_state_of_the_other_slot() {
    for slot in Slot::ALL {
        let peer = Slot::ALL[1 - slot as usize];
        for other in [None].into_iter().chain(STATES.map(Some)) {
            for state in STATES {
                let mut states = [other; 2];
                states[slot as usize] = Some(state);
                with(states, |t| {
                    let case = (slot, state, other);
                    let before = other.map(|_| t.seen(peer));
                    let line = |seen: Option<(u32, HashMap<u32, u32>, bool)>| {
                        seen.map(|(lock, _, on)| (lock, on))
                    };
                    let wanted = match state {
                        State::Ready => 1,
                        State::AsksPin => PIN,
                        State::AsksPuk => PUK,
                        _ => 0,
                    };
                    assert_eq!(t.seen(slot).0, wanted, "{case:?}");
                    assert_eq!(t.seen(slot).2, state != State::Ready, "{case:?}");
                    t.signals.clear();
                    let end = match state {
                        State::AsksPuk => t.act(slot, Act::Puk, UNBLOCK),
                        State::Ready => t.act(slot, Act::On, RIGHT),
                        _ => t.act(slot, Act::Pin, RIGHT),
                    };
                    let mut tried = [0; 2];
                    if state == State::Blocked {
                        assert_eq!(end, Err("MobileEquipment.SimWrong".into()), "{case:?}");
                        let left = HashMap::from([(2, 0), (4, 0)]);
                        assert_eq!(t.seen(slot).1, left, "nothing to offer");
                    } else {
                        assert_eq!(end, Ok(()), "{case:?}");
                        tried[slot as usize] = 1;
                        assert_eq!(t.told(slot), Some(true), "{case:?}");
                        assert_eq!(t.seen(slot).0, 1);
                        assert!(t.seen(slot).2);
                        // Off again, and the setting is read, not guessed.
                        assert_eq!(t.act(slot, Act::Off, RIGHT), Ok(()), "{case:?}");
                        assert_eq!(t.told(slot), Some(false), "{case:?}");
                        assert!(!t.seen(slot).2);
                        tried[slot as usize] = 2;
                    }
                    assert_eq!(t.tried(), tried, "{case:?}");
                    t.untouched(peer);
                    let after = other.map(|_| t.seen(peer));
                    assert_eq!(line(after), line(before), "{case:?}");
                });
            }
        }
    }
}

/// The names which the settings know, and the state before the answer.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_wrong_code_is_told_with_the_tries_left_before_its_answer() {
    for slot in Slot::ALL {
        for other in [None, Some(State::Ready)] {
            let mut states = [other; 2];
            states[slot as usize] = Some(State::AsksPin);
            with(states, |t| {
                for (name, left) in [
                    ("MobileEquipment.IncorrectPassword", 2),
                    ("MobileEquipment.IncorrectPassword", 1),
                    ("MobileEquipment.SimPuk", 0),
                ] {
                    t.signals.clear();
                    assert_eq!(t.act(slot, Act::Pin, "0000"), Err(name.into()));
                    let path = modem(slot).to_string();
                    assert!(t
                        .signals
                        .iter()
                        .any(|(at, names)| *at == path && names.contains(&"UnlockRetries".into())));
                    assert_eq!(t.seen(slot).1[&2], left);
                }
                t.pass(400);
                assert_eq!(t.seen(slot).0, PUK);
                // Not the PIN any more, and nothing goes to the card for it.
                let refused = t.act(slot, Act::Pin, RIGHT);
                assert_eq!(refused, Err("Core.WrongState".into()));
                let wrong = t.act(slot, Act::Puk, "00000000");
                assert_eq!(wrong, Err("MobileEquipment.IncorrectPassword".into()));
                assert_eq!(t.seen(slot).1[&4], 9);
                assert_eq!(t.act(slot, Act::Puk, UNBLOCK), Ok(()));
                assert_eq!(t.tried()[slot as usize], 5);
                assert_eq!(t.act(slot, Act::Change, RIGHT), Ok(()));
                assert_eq!(t.told(slot), Some(true));
            });
        }
    }
}

/// The owner on 25 December: the setting of SIM2 was not known, and the
/// request to switch the PIN on was refused without a word.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn an_unread_setting_refuses_nobody() {
    for slot in Slot::ALL {
        for other in [None].into_iter().chain(STATES.map(Some)) {
            let mut states = [other; 2];
            states[slot as usize] = Some(State::Ready);
            with(states, |t| {
                assert_eq!(t.told(slot), None);
                assert_eq!(t.act(slot, Act::On, RIGHT), Ok(()));
                assert_eq!(t.told(slot), Some(true));
                // Again and again, without a new start of the service.
                let wrong = t.act(slot, Act::Off, "0000");
                assert_eq!(wrong, Err("MobileEquipment.IncorrectPassword".into()));
                assert_eq!(t.act(slot, Act::Off, RIGHT), Ok(()));
                assert_eq!(t.act(slot, Act::On, RIGHT), Ok(()));
                // What is so already needs no code.
                let again = t.act(slot, Act::On, RIGHT);
                assert_eq!(again, Err("Core.WrongState".into()));
                assert_eq!(t.tried()[slot as usize], 4);
            });
        }
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn nothing_goes_out_in_flight_mode_in_a_call_or_with_a_malformed_code() {
    for slot in Slot::ALL {
        with([Some(State::Ready); 2], |t| {
            t.known(slot);
            let sent = t.modem().codes();
            for (act, code) in [(Act::On, "123"), (Act::On, "12a4"), (Act::Change, "")] {
                let refused = t.act(slot, act, code);
                assert_eq!(refused, Err("Core.InvalidArgs".into()));
            }
            // The other SIM is on the phone: the modem has no time for this.
            t.b.call(Slot::ALL[1 - slot as usize], true).unwrap();
            assert_eq!(t.act(slot, Act::On, RIGHT), Err("Core.InProgress".into()));
            t.b.call(slot, false).unwrap();
            t.pass(30);
            let policy = t.b.m.policy.unwrap();
            let off = policy.profile.root.join("run/a22x-radio-off");
            std::fs::create_dir_all(off.parent().unwrap()).unwrap();
            std::fs::write(&off, "").unwrap();
            assert_eq!(t.act(slot, Act::On, RIGHT), Err("Core.WrongState".into()));
            std::fs::remove_file(&off).unwrap();
            assert_eq!(t.modem().codes(), sent);
            assert_eq!(t.act(slot, Act::On, RIGHT), Ok(()));
        });
        // An empty slot has no card object at all.
        let mut states = [Some(State::Ready); 2];
        states[slot as usize] = None;
        with(states, |t| {
            assert!(t.act(slot, Act::On, RIGHT).is_err());
            assert!(t.act(slot, Act::Pin, RIGHT).is_err());
            assert_eq!(t.modem().codes(), 0);
        });
    }
}

/// Another card into the same slot, with and without a lock, and a new start
/// of the service: what was read of the old one is not shown for the new one.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_changed_card_and_a_new_start_are_read_anew() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let peer = Slot::ALL[1 - i];
        for other in [None, Some(State::Ready), Some(State::AsksPin)] {
            let mut states = [other; 2];
            states[i] = Some(State::AsksPin);
            with(states, |t| {
                assert_eq!(t.act(slot, Act::Pin, RIGHT), Ok(()));
                assert_eq!(t.told(slot), Some(true));
                t.modem().put_card(i, None);
                t.pass(400);
                assert_eq!(t.told(slot), None);
                t.modem().put_card(i, Some(Card::new(State::Ready)));
                t.pass(400);
                assert_eq!(t.told(slot), None, "nobody has read this card");
                assert!(!t.seen(slot).2);
                t.modem().put_card(i, Some(Card::new(State::AsksPuk)));
                t.pass(400);
                assert_eq!(t.seen(slot).0, PUK);
                assert_eq!(t.act(slot, Act::Puk, UNBLOCK), Ok(()));
                // The service starts anew. The module and the cards stay.
                let codes = t.modem().codes();
                let modem = t.b.m.sim_locks.lab.take();
                t.b.m.sim_locks = SimLocks {
                    lab: modem,
                    ..SimLocks::default()
                };
                t.pass(400);
                assert_eq!(t.told(slot), Some(true));
                assert_eq!(t.modem().codes(), codes, "no code without a person");
                assert_eq!(t.tried()[peer as usize], 0);
            });
        }
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_phone_without_cards_is_quiet_and_takes_one_at_any_time() {
    with([None, None], |t| {
        t.pass(900);
        assert!(t.modem().sent.is_empty());
        assert_eq!(t.signals, []);
        assert!(!t.b.m.sim_locks_listening() && !t.b.m.controls_busy());
        for (i, state) in [(1, State::AsksPin), (0, State::AsksPuk)] {
            t.modem().put_card(i, Some(Card::new(state)));
            t.pass(400);
            let slot = Slot::ALL[i];
            let (act, code) = if i == 1 {
                (Act::Pin, RIGHT)
            } else {
                (Act::Puk, UNBLOCK)
            };
            assert_eq!(t.act(slot, act, code), Ok(()));
            assert_eq!(t.seen(slot).0, 1);
        }
        assert_eq!(t.tried(), [1, 1]);
    });
}

/// An older module has no such file: SIM1 cannot switch its PIN there.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn without_the_file_of_the_module_nothing_new_is_promised() {
    with([Some(State::Ready); 2], |t| {
        t.b.m.sim_locks = SimLocks::default();
        let old = crate::bus::refused("Unsupported", "")
            .errorname()
            .to_string();
        let end = t.ask(t.call(Slot::One, "EnablePin").append2(RIGHT, true));
        assert_eq!(end.unwrap_err(), old.rsplit_once(".Error.").unwrap().1);
        assert_eq!(t.told(Slot::One), None);
    });
}

/// The file itself: only the right one, and every refusal by its number.
#[test]
fn only_the_private_file_of_the_module_is_used() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("a22x-sim-lock-{}", std::process::id()));
    let path = root.join(NODE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "text\n").unwrap();
    let uid = root.metadata().unwrap().uid();
    let mode = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o600);
    let mut node = Node { root: &root, uid };
    assert_eq!(node.text().as_deref(), Some("text\n"));
    assert_eq!(node.put(b"1234"), Sent::Yes);
    mode(0o644);
    assert_eq!((node.text(), node.put(b"1234")), (None, Sent::Gone));
    mode(0o600);
    let mut other = Node {
        root: &root,
        uid: uid + 1,
    };
    assert_eq!((other.text(), other.put(b"1234")), (None, Sent::Gone));
    std::fs::remove_dir_all(&root).unwrap();
}

/// A card which has just opened is left to its readers, for a limited time
/// and with the true reason. A network, or the end of this time, is enough.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_card_which_has_just_opened_waits_a_few_seconds_at_most() {
    for slot in Slot::ALL {
        with([Some(State::Ready); 2], |t| {
            t.known(slot);
            let i = slot as usize;
            t.b.lines(|l| {
                let r = l[i].as_mut().unwrap();
                (r.status, r.registration, r.access) = (LineState::Searching, 2, 0);
                (r.packet, r.packet_code, r.circuit) = (0, None, false);
                match &mut r.owner {
                    Witness::Primary(event) => *event += 1,
                    Witness::Secondary(g) => {
                        g.serial += 1;
                        g.card.card_event += 1;
                    }
                }
            })
            .unwrap();
            let sent = t.modem().codes();
            assert_eq!(t.act(slot, Act::On, RIGHT), Err("Core.InProgress".into()));
            assert_eq!(t.modem().codes(), sent);
            // The other line is registered and does not wait with it.
            let peer = Slot::ALL[1 - i];
            assert_eq!(t.act(peer, Act::On, RIGHT), Ok(()));
            let (_, at) = t.b.m.sim_locks.opened[i].as_mut().unwrap();
            *at -= STARTS_NS;
            assert_eq!(t.act(slot, Act::On, RIGHT), Ok(()));
            assert_eq!(t.modem().codes(), sent + 2);
        });
    }
}
