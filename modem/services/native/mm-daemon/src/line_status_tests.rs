// SPDX-License-Identifier: GPL-2.0-or-later
use super::{lab::Bench, *};
use crate::{
    admission::Admission,
    bus::{line_services, CALL, LINE_SERVICES, MODEM, VOICE},
    mm_wait,
    startup_tests::Fixture,
};
use dbus::{arg::RefArg, blocking::Connection, channel::Sender, Message, MessageType};
use std::time::Duration;

const FACTS: Facts = Facts {
    flight: false,
    switched_on: true,
    allowed: Some(30),
    registered: true,
    roaming: false,
    lte: true,
    call: false,
};

#[test]
fn the_reason_names_the_first_obstacle_and_guesses_nothing() {
    let refused = History::fixture(Some(Why::Refused), Some(true));
    let word = |facts| reason(facts, Some(&refused));
    assert_eq!(word(FACTS), "refused");
    for (facts, expected) in [
        (
            Facts {
                roaming: true,
                ..FACTS
            },
            "refused-roaming",
        ),
        (
            Facts {
                lte: false,
                ..FACTS
            },
            "no-lte",
        ),
        (
            Facts {
                lte: false,
                call: true,
                ..FACTS
            },
            "call",
        ),
        (
            Facts {
                registered: false,
                lte: false,
                ..FACTS
            },
            "no-service",
        ),
        (
            Facts {
                allowed: Some(6),
                registered: false,
                ..FACTS
            },
            "network-mode",
        ),
        (
            Facts {
                switched_on: false,
                allowed: Some(6),
                ..FACTS
            },
            "switched-off",
        ),
        (
            Facts {
                flight: true,
                switched_on: false,
                ..FACTS
            },
            "flight",
        ),
    ] {
        assert_eq!(word(facts), expected);
    }
    for (why, expected) in [
        (Some(Why::NoAnswer), "no-answer"),
        (Some(Why::Sim), "sim-refused"),
        (None, "starting"),
    ] {
        let h = History::fixture(why, Some(true));
        assert_eq!(reason(FACTS, Some(&h)), expected);
    }
    for (connected, expected) in [(Some(false), "no-connection"), (None, "unknown")] {
        let h = History::fixture(None, connected);
        assert_eq!(reason(FACTS, Some(&h)), expected);
    }
    assert_eq!(reason(FACTS, None), "unknown");
}

#[test]
fn generations_come_from_the_reported_technology_only() {
    for (access, modes) in [
        (0, 0),
        (1 << 1, 2),
        (1 << 5, 4),
        (1 << 9, 4),
        (1 << 14, 8),
        (1 << 15, 16),
        (1 << 14 | 1 << 15, 24),
    ] {
        assert_eq!(generations(access), modes);
    }
}

#[test]
fn a_repeated_refusal_does_not_push_out_other_events() {
    let mut e = Events::default();
    e.push("forwarded", 1);
    for at in 2..100 {
        e.ims(Some(false), None, at);
        e.ims(Some(false), Some(Why::Refused), at);
    }
    let names: Vec<_> = e.list.iter().copied().collect();
    assert_eq!(names, [("ims-refused", 99), ("forwarded", 1)]);
    e.ims(None, Some(Why::Refused), 100);
    e.ims(Some(true), None, 101);
    e.ims(None, None, 102);
    e.ims(Some(false), None, 103);
    assert_eq!(e.list[0], ("ims-lost", 103));
    assert_eq!(e.list[1], ("ims-registered", 101));
    for (at, name) in ["a", "b", "c", "d", "e", "f", "g", "h", "i"]
        .iter()
        .enumerate()
    {
        e.push(name, at as u64);
    }
    assert_eq!(e.list.len(), EVENTS);
    // A new card has its own list.
    e.follow(Binding {
        slot: Slot::One,
        generation: 2,
    });
    assert!(e.list.is_empty());
}

type Reply = std::result::Result<Message, String>;

struct Client<'a> {
    bus: &'a Connection,
    owner: String,
}

impl Client<'_> {
    fn send(&self, message: Message) -> u32 {
        let serial = self.bus.send(message).unwrap();
        self.bus.channel().flush();
        serial
    }

    /// The reply to one call, and how many status signals came before it.
    fn take(&self, serial: u32, signals: &mut u32) -> Option<Reply> {
        let until = mm_wait::Deadline::after(|| Duration::from_millis(30)).unwrap();
        while !until.due().unwrap() {
            let (message, _) = mm_wait::wait(self.bus.channel(), until, &[]).unwrap();
            let mut m = message?;
            if m.member().as_deref() == Some("LineStatusChanged") {
                *signals += 1;
            }
            if m.get_reply_serial() == Some(serial) {
                return Some(match m.msg_type() {
                    MessageType::MethodReturn => Ok(m),
                    _ => Err(m.as_result().unwrap_err().name().unwrap().to_owned()),
                });
            }
        }
        None
    }

    fn ask(&self, bench: &mut Bench<'_>, message: Message) -> Reply {
        let serial = self.send(message);
        for _ in 0..50 {
            bench.serve(Duration::from_millis(30)).unwrap();
            if let Some(reply) = self.take(serial, &mut 0) {
                return reply;
            }
        }
        panic!("no reply")
    }

    fn call(&self, path: &str, iface: &str, member: &str) -> Message {
        Message::new_method_call(&*self.owner, path, iface, member).unwrap()
    }

    fn status(&self, bench: &mut Bench<'_>, slot: Slot) -> Props {
        let reply = self
            .ask(bench, self.call(ROOT, EXT, "GetLineStatus"))
            .unwrap();
        let (version, mut rows): (u32, Rows) = reply.read2().unwrap();
        assert_eq!(version, 1);
        let (card, number, epoch, fields) = rows.remove(&modem(slot)).unwrap();
        assert_eq!((card, number), (sim(slot), u32::from(slot.number())));
        assert_eq!(epoch, bench.m.generations()[slot as usize]);
        fields
    }

    fn choose(
        &self,
        bench: &mut Bench<'_>,
        slot: Slot,
        modes: u32,
    ) -> std::result::Result<(), String> {
        let call = self.call(&modem(slot), MODEM, "SetCurrentModes");
        self.ask(bench, call.append1((modes, 0u32))).map(drop)
    }
}

fn number(fields: &Props, key: &str) -> Option<u64> {
    fields.get(key)?.0.as_u64()
}
fn word<'a>(fields: &'a Props, key: &str) -> Option<&'a str> {
    fields.get(key)?.0.as_str()
}
fn events(fields: &Props) -> Vec<String> {
    let list = fields["events"].0.as_iter().unwrap();
    list.map(|row| {
        let mut row = row.as_iter().unwrap();
        row.next().unwrap().as_str().unwrap().to_owned()
    })
    .collect()
}

fn with(run: impl FnOnce(&mut Bench<'_>, &Client<'_>, &Admission)) {
    let bus = Fixture::new().unwrap();
    let policy = Admission::bench();
    let mut bench = Bench::new(&bus.owner, &policy).unwrap();
    let client = Client {
        bus: &bus.observer,
        owner: bus.owner.unique_name().to_string(),
    };
    run(&mut bench, &client, &policy);
}

const IN_PROGRESS: &str = "org.freedesktop.ModemManager1.Error.Core.InProgress";
const FAILED: &str = "org.freedesktop.ModemManager1.Error.Core.Failed";

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn both_lines_are_told_apart_with_their_reasons_and_times() {
    with(|b, c, _| {
        for slot in Slot::ALL {
            let s = c.status(b, slot);
            assert_eq!(number(&s, "mode_selected"), Some(30));
            assert_eq!(number(&s, "mode_actual"), Some(8));
            assert_eq!(number(&s, "ims_state"), Some(2));
            assert_eq!(word(&s, "ims_reason"), None);
            assert_eq!(word(&s, "voice_over"), Some("ims"));
            assert_eq!(word(&s, "ims_video"), Some("not-offered"));
            assert_eq!(word(&s, "service"), Some("home"));
        }
        // 5G is for the data line only; the other one says so.
        assert_eq!(number(&c.status(b, Slot::One), "mode_allowed"), Some(30));
        assert_eq!(number(&c.status(b, Slot::Two), "mode_allowed"), Some(14));
        for (one, slot) in Slot::ALL.into_iter().zip([Slot::Two, Slot::One]) {
            b.ims(slot, "refused").unwrap();
            let s = c.status(b, slot);
            assert_eq!(number(&s, "ims_state"), Some(1));
            assert_eq!(word(&s, "ims_reason"), Some("refused"));
            let attempt = number(&s, "ims_attempt_ms").unwrap();
            assert_eq!(number(&s, "ims_next_try_ms"), Some(attempt + 30_000));
            // The line itself still works, over the circuit network.
            assert_eq!(word(&s, "voice_over"), Some("circuit"));
            assert_eq!(events(&s)[0], "ims-refused");
            let other = c.status(b, one);
            assert_eq!(number(&other, "ims_state"), Some(2));
            assert_eq!(word(&other, "voice_over"), Some("ims"));
            b.ims(slot, "up").unwrap();
            let s = c.status(b, slot);
            assert_eq!(word(&s, "ims_reason"), None);
            assert_eq!(number(&s, "ims_next_try_ms"), None);
        }
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn messages_over_ims_are_told_for_each_line_by_itself() {
    with(|b, c, _| {
        for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
            let owner = b.m.backend.line(slot).owner;
            for (offer, usable, expected) in [
                (None, true, "not-offered"),
                (Some(false), false, "unavailable"),
                (Some(true), false, "unknown"),
                (Some(true), true, "available"),
            ] {
                b.m.work.ims_sms_fixture(owner, offer, usable);
                let s = c.status(b, slot);
                assert_eq!(word(&s, "ims_messages"), Some(expected));
                let s = c.status(b, other);
                assert_eq!(word(&s, "ims_messages"), Some("not-offered"));
            }
            b.m.work.ims_sms_fixture(owner, None, false);
        }
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn roaming_denial_and_the_volte_switch_have_their_own_words() {
    with(|b, c, _| {
        b.lines(|l| {
            let r = l[1].as_mut().unwrap();
            (r.status, r.registration) = (LineState::Roaming, 5);
        })
        .unwrap();
        b.ims(Slot::Two, "refused").unwrap();
        let s = c.status(b, Slot::Two);
        assert_eq!(word(&s, "service"), Some("roaming"));
        assert_eq!(s["roaming"].0.as_u64(), Some(1));
        assert_eq!(word(&s, "ims_reason"), Some("refused-roaming"));
        assert_eq!(s["voice_ready"].0.as_u64(), Some(1));
        assert_eq!(s["sms_ready"].0.as_u64(), Some(1));
        b.lines(|l| {
            let r = l[1].as_mut().unwrap();
            (r.status, r.registration) = (LineState::Searching, 3);
        })
        .unwrap();
        let s = c.status(b, Slot::Two);
        assert_eq!(word(&s, "service"), Some("denied"));
        // Without a network nobody knows whether it would be roaming.
        assert!(!s.contains_key("roaming"));
        assert_eq!(word(&s, "voice_over"), Some("none"));
        assert_eq!(s["sms_ready"].0.as_u64(), Some(0));
        assert_eq!(number(&s, "mode_actual"), Some(0));
        assert_eq!(events(&s)[0], "registration-denied");
        assert!(!events(&c.status(b, Slot::One)).contains(&"registration-denied".into()));
        let epoch = b.m.generations()[0];
        let off = c.call(&line_services(Slot::One), LINE_SERVICES, "SetVolte");
        c.ask(b, off.append2(epoch, false)).unwrap();
        b.lab().ims[0] = Some(false);
        let s = c.status(b, Slot::One);
        assert_eq!(s["ims_allowed"].0.as_u64(), Some(0));
        assert_eq!(word(&s, "ims_reason"), Some("switched-off"));
    });
}

/// The other slot is empty. 4G and 5G of the only card change with one plain
/// command each, and the choice of the absent card stays as it was.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn the_only_card_changes_between_4g_and_5g_without_a_second_one() {
    for slot in Slot::ALL {
        with(|b, c, policy| {
            let peer = 1 - slot as usize;
            b.lines(|l| l[peer] = None).unwrap();
            b.m.only_card = Some(slot);
            b.lab().data = Some(slot);
            b.m.data_seen = Some(slot);
            // Nothing waits for a line which is not there.
            b.lab().free[peer] = false;
            // A modem starts with all networks.
            b.lab().held[slot as usize] = 30;
            for wanted in [14, 30, 2, 30] {
                assert_eq!(c.choose(b, slot, wanted), Ok(()));
                assert_eq!(b.lab().sent.last(), Some(&(slot, wanted)));
                let saved = policy.profile.saved_networks().unwrap();
                assert_eq!((saved[slot as usize], saved[peer]), (wanted, 30));
                let s = c.status(b, slot);
                assert_eq!(number(&s, "mode_selected"), Some(u64::from(wanted)));
                assert_eq!(number(&s, "mode_allowed"), Some(u64::from(wanted)));
                assert_eq!(word(&s, "mode_result"), Some("applied"));
            }
            assert_eq!(b.lab().sent.len(), 4);
        });
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_mode_chosen_during_a_call_waits_for_its_end() {
    // The call can be on either line: they share one radio.
    for busy in Slot::ALL {
        with(|b, c, policy| {
            let saved = || policy.profile.saved_networks().unwrap();
            b.call(busy, true).unwrap();
            assert_eq!(c.choose(b, Slot::One, 14), Err(IN_PROGRESS.into()));
            for _ in 0..3 {
                b.serve(Duration::from_millis(900)).unwrap();
                let s = c.status(b, Slot::One);
                assert_eq!(number(&s, "mode_pending"), Some(14));
                assert_eq!(word(&s, "mode_waits_for"), Some("call"));
                // Not saved, not sent, and not shown as if it held.
                assert_eq!(number(&s, "mode_selected"), Some(30));
                assert!(b.lab().sent.is_empty() && saved() == [30; 2]);
            }
            b.call(busy, false).unwrap();
            b.serve(Duration::from_millis(60)).unwrap();
            assert_eq!(
                word(&c.status(b, Slot::One), "mode_waits_for"),
                Some("lines")
            );
            b.serve(Duration::from_millis(2600)).unwrap();
            let s = c.status(b, Slot::One);
            assert_eq!(b.lab().sent, [(Slot::One, 14)]);
            assert_eq!(saved(), [14, 30]);
            assert_eq!(number(&s, "mode_pending"), None);
            assert_eq!(word(&s, "mode_result"), Some("applied"));
            assert_eq!(number(&s, "mode_selected"), Some(14));
            assert_eq!(number(&s, "mode_allowed"), Some(14));
        });
    }
}

/// DSDS-27: three things wait for the end of a call. Each happens once, by
/// itself and in its newest form, and neither line is disturbed by it.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn what_waited_for_a_call_happens_once_and_leaves_both_lines_alone() {
    for busy in Slot::ALL {
        with(|b, c, policy| {
            let before = b.m.generations();
            b.call(busy, true).unwrap();
            // An older wish of the same SIM, a newer one, and the other SIM.
            assert_eq!(c.choose(b, Slot::One, 6), Err(IN_PROGRESS.into()));
            assert_eq!(c.choose(b, Slot::One, 14), Err(IN_PROGRESS.into()));
            assert_eq!(c.choose(b, Slot::Two, 6), Err(IN_PROGRESS.into()));
            // VoLTE of the line in the call stays with the call.
            let epoch = b.m.generations()[busy as usize];
            for on in [false, true] {
                let m = c.call(&line_services(busy), LINE_SERVICES, "SetVolte");
                c.ask(b, m.append2(epoch, on)).unwrap();
            }
            b.serve(Duration::from_millis(1200)).unwrap();
            assert!(b.lab().sent.is_empty());
            for slot in Slot::ALL {
                let s = c.status(b, slot);
                assert_eq!(number(&s, "ims_state"), Some(2));
                assert_eq!(word(&s, "voice_over"), Some("ims"));
            }
            b.lab().answer = Some(true);
            b.call(busy, false).unwrap();
            // The end of the call by itself changes nothing.
            b.serve(Duration::from_millis(1000)).unwrap();
            assert!(b.lab().sent.is_empty());
            let mut seen = 0;
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(20));
                b.turn().unwrap();
                let sent = b.lab().sent.len();
                assert!(sent <= seen + 1, "two changes in one turn");
                seen = sent;
                b.lab().answer = Some(true);
            }
            let mut sent = b.lab().sent.clone();
            sent.sort_unstable();
            assert_eq!(sent, [(Slot::One, 14), (Slot::Two, 6)]);
            assert_eq!(policy.profile.saved_networks(), Some([14, 6]));
            // The same lines, ready, and the next caller gets through.
            assert_eq!(b.m.generations(), before);
            for slot in Slot::ALL {
                let s = c.status(b, slot);
                assert_eq!(number(&s, "ims_state"), Some(2));
                assert_eq!(word(&s, "voice_over"), Some("ims"));
                assert_eq!(number(&s, "mode_pending"), None);
                assert!(!events(&s).contains(&"ims-lost".into()));
                b.call(slot, true).unwrap();
                b.serve(Duration::from_millis(60)).unwrap();
                b.call(slot, false).unwrap();
            }
            b.serve(Duration::from_millis(2500)).unwrap();
            assert_eq!(b.lab().sent.len(), 2);
        });
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_mode_waits_while_the_ims_of_its_own_line_registers_anew() {
    for slot in Slot::ALL {
        with(|b, c, _| {
            b.lab().free[slot as usize] = false;
            let call = c.call(&modem(slot), MODEM, "SetCurrentModes");
            let serial = c.send(call.append1((6u32, 0u32)));
            b.serve(Duration::from_millis(1500)).unwrap();
            assert!(c.take(serial, &mut 0).is_none());
            assert_eq!((b.lab().sent.len(), b.lab().reads), (0, [0; 2]));
            // Its own client is told as soon as the line is free.
            b.lab().free[slot as usize] = true;
            b.serve(Duration::from_millis(200)).unwrap();
            assert!(c.take(serial, &mut 0).unwrap().is_ok());
            assert_eq!(b.lab().sent, [(slot, 6)]);
            let s = c.status(b, slot);
            assert_eq!(word(&s, "mode_result"), Some("applied"));
        });
    }
}

/// 24.12.: a card in the slot of another one took over its choice.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_card_takes_its_choices_to_the_other_slot() {
    const A: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 1];
    const B: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 2];
    for slot in Slot::ALL {
        with(|b, c, policy| {
            let peer = Slot::ALL[1 - slot as usize];
            let networks = |s: Slot| policy.profile.saved_networks().unwrap()[s as usize];
            let volte = |s: Slot| policy.profile.volte_now(s).unwrap().0;
            let now = || (networks(slot), networks(peer), volte(slot), volte(peer));
            let seen = |b: &mut Bench<'_>, slot, card| {
                let owner = b.m.backend.line(slot).owner;
                b.m.card_seen(owner, card);
                // Longer than a wish without a call waits.
                b.serve(Duration::from_millis(2600)).unwrap();
            };
            let name = |b: &mut Bench<'_>, slot| {
                let s = c.status(b, slot);
                word(&s, "card").map(str::to_owned)
            };
            assert_eq!(name(b, slot), None);
            seen(b, slot, Some(&A));
            seen(b, peer, Some(&B));
            let names = [name(b, slot), name(b, peer)];
            assert!(names[0].is_some() && names[0] != names[1]);
            assert!(b.lab().sent.is_empty());
            assert_eq!(c.choose(b, slot, 6), Ok(()));
            b.m.set_volte(slot, false).unwrap();
            assert_eq!(now(), (6, 30, false, true));
            b.serve(Duration::from_millis(200)).unwrap();
            b.swap(slot).unwrap();
            b.swap(peer).unwrap();
            // Until the cards are read nobody knows better, and no program
            // takes a new card for the old one.
            b.serve(Duration::from_millis(200)).unwrap();
            assert_eq!(now(), (6, 30, false, true));
            assert_eq!((name(b, slot), name(b, peer)), (None, None));
            // The modem would not get the narrower one meanwhile either.
            assert_eq!(b.m.networks_of_cards([6, 6]), None);
            assert_eq!(b.m.networks_of_cards([30; 2]), Some([30; 2]));
            seen(b, peer, Some(&A));
            assert_eq!(now(), (6, 6, false, false));
            seen(b, slot, Some(&B));
            assert_eq!(now(), (30, 6, true, false));
            assert_eq!([name(b, peer), name(b, slot)], names);
            // A card which does not tell its number keeps what is there.
            b.swap(peer).unwrap();
            seen(b, peer, None);
            assert_eq!(now(), (30, 6, true, false));
        });
    }
}

/// 23.12.: 4G was chosen for SIM1 and taken. The way back to 5G was refused
/// for minutes, although nobody was on the phone.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn each_sim_changes_its_mode_whatever_the_other_one_is_doing() {
    for slot in Slot::ALL {
        with(|b, c, policy| {
            let peer = Slot::ALL[1 - slot as usize];
            b.lab().data = Some(slot);
            b.m.data_seen = Some(slot);
            b.lab().held = [14; 2];
            b.lab().held[slot as usize] = 30;
            // The other line never becomes steady, in no direction.
            b.lab().free[peer as usize] = false;
            for wanted in [14, 30, 6, 30, 14, 30] {
                assert_eq!(c.choose(b, slot, wanted), Ok(()));
                assert_eq!(b.lab().held[slot as usize], wanted);
                let saved = policy.profile.saved_networks().unwrap();
                assert_eq!(saved[slot as usize], wanted);
                assert_eq!(saved[peer as usize], 30);
                let s = c.status(b, slot);
                assert_eq!(number(&s, "mode_selected"), Some(u64::from(wanted)));
                assert_eq!(number(&s, "mode_allowed"), Some(u64::from(wanted)));
                assert_eq!(s["mode_confirmed"].0.as_u64(), Some(1));
                assert_eq!(number(&s, "mode_pending"), None);
                // The choice of the other SIM and what it has are two things.
                let other = c.status(b, peer);
                assert_eq!(number(&other, "mode_selected"), Some(30));
                assert_eq!(number(&other, "mode_allowed"), Some(14));
            }
            assert!(b.lab().sent.iter().all(|(s, _)| *s == slot));
            assert_eq!(b.lab().sent.len(), 6);
            assert_eq!(b.lab().reads[peer as usize], 0);
            // Chosen again: the modem holds it, so it is left alone.
            assert_eq!(c.choose(b, slot, 30), Ok(()));
            assert_eq!(b.lab().sent.len(), 6);
        });
    }
}

/// The modem had taken 5G for the data line, the file said 4G.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_choice_which_the_modem_holds_already_is_read_and_kept() {
    with(|b, c, policy| {
        c.choose(b, Slot::One, 14).unwrap();
        b.lab().sent.clear();
        b.lab().held[0] = 30;
        // An order for both SIMs ended in the middle and proves nothing.
        b.m.modes.as_mut().unwrap().choose(Slot::One, 14, 0);
        c.choose(b, Slot::One, 30).unwrap();
        assert!(b.lab().sent.is_empty());
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        // A lost command is repeated within the same request.
        b.lab().lose = 1;
        c.choose(b, Slot::One, 14).unwrap();
        assert_eq!(b.lab().held, [14, 14]);
        // For the SIM without the data 5G is a wish: it gets 4G for now.
        c.choose(b, Slot::Two, 6).unwrap();
        c.choose(b, Slot::Two, 30).unwrap();
        assert_eq!(b.lab().held, [14, 14]);
        assert_eq!(policy.profile.saved_networks(), Some([14, 30]));
    });
}

/// The service was stopped between the command and the file, or an order for
/// both SIMs ended early.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_modem_which_holds_something_else_is_put_right_once() {
    with(|b, c, policy| {
        b.lab().held = [14, 30];
        let look = |b: &mut Bench<'_>| {
            for _ in 0..3 {
                b.m.controls.look_due();
                b.serve(Duration::from_millis(200)).unwrap();
            }
        };
        b.call(Slot::Two, true).unwrap();
        look(b);
        assert_eq!(b.lab().reads, [0; 2]);
        b.call(Slot::Two, false).unwrap();
        look(b);
        // First the SIM without the data gives up 5G.
        assert_eq!(b.lab().sent, [(Slot::Two, 14), (Slot::One, 30)]);
        assert_eq!(b.lab().held, [30, 14]);
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        for slot in Slot::ALL {
            let s = c.status(b, slot);
            assert_eq!(s["mode_confirmed"].0.as_u64(), Some(1));
            // Nobody asked, so nobody is told of a result.
            assert_eq!(word(&s, "mode_result"), None);
        }
        let reads = b.lab().reads;
        look(b);
        assert_eq!((b.lab().reads, b.lab().sent.len()), (reads, 2));
        // The data has moved: looked at again, this time with both right.
        (b.lab().data, b.lab().held) = (Some(Slot::Two), [14, 30]);
        b.serve(Duration::from_millis(60)).unwrap();
        look(b);
        assert_eq!(b.lab().reads, [reads[0] + 1, reads[1] + 1]);
        assert_eq!(b.lab().sent.len(), 2);
    });
}

/// 23.12.: the order for SIM2 ended after its sixth command, the data went
/// back to SIM1, and 5G stayed with SIM2.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn an_order_which_ended_early_does_not_keep_5g_from_the_data() {
    for old in Slot::ALL {
        with(|b, c, policy| {
            let new = Slot::ALL[1 - old as usize];
            let (i, j) = (old as usize, new as usize);
            let to = |b: &mut Bench<'_>, slot: Slot| {
                (b.lab().data, b.lab().linked) = (Some(slot), false);
                b.m.data_seen = Some(slot);
                b.serve(Duration::from_millis(100)).unwrap();
                b.lab().linked = true;
                b.serve(Duration::from_millis(100)).unwrap();
            };
            to(b, old);
            (b.lab().held[i], b.lab().held[j]) = (14, 14);
            let nr = a22x_n084_io::Networks::Upto5g;
            b.lab().send(old, true, nr).unwrap();
            b.lab().sent.clear();
            b.m.controls.order_ended(6);
            // Soon only a reading, and only where a command came last.
            b.serve(Duration::from_millis(1300)).unwrap();
            assert_eq!((b.lab().reads[i], b.lab().reads[j]), (1, 0));
            assert!(b.lab().sent.is_empty());
            // The data goes back. For the case that the next order fails too:
            for _ in 0..2 {
                to(b, new);
                assert!(b.lab().sent.is_empty());
                b.m.controls.look_due();
                b.serve(Duration::from_millis(400)).unwrap();
                assert_eq!(b.lab().sent, [(old, 14), (new, 30)]);
                assert_eq!((b.lab().held[i], b.lab().held[j]), (14, 30));
                assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
                for (slot, modes) in [(old, 14), (new, 30)] {
                    let s = c.status(b, slot);
                    assert_eq!(number(&s, "mode_selected"), Some(30));
                    assert_eq!(number(&s, "mode_allowed"), Some(modes));
                    assert_eq!(s["mode_confirmed"].0.as_u64(), Some(1));
                }
                // Away and back at once, with the same end.
                to(b, old);
                (b.lab().held[i], b.lab().held[j]) = (30, 14);
                b.lab().sent.clear();
            }
        });
    }
}

/// Without a hook of the test: eight seconds after the data has connected.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn the_modes_are_put_right_soon_after_the_data_has_connected() {
    with(|b, _, _| {
        b.lab().held = [14, 30];
        b.serve(Duration::from_millis(9000)).unwrap();
        assert_eq!(b.lab().reads, [0; 2]);
        b.lab().linked = true;
        b.serve(Duration::from_millis(7000)).unwrap();
        assert_eq!(b.lab().reads, [0; 2]);
        b.serve(Duration::from_millis(1800)).unwrap();
        assert_eq!(b.lab().sent, [(Slot::Two, 14), (Slot::One, 30)]);
        assert_eq!(b.lab().held, [30, 14]);
    });
}

/// Not while a new card is on its way to IMS: the modem would register it
/// anew in the middle of that.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_new_card_registers_before_its_network_mode_changes() {
    with(|b, _, _| {
        (b.lab().held, b.lab().linked, b.lab().registers) = ([14, 30], true, true);
        b.serve(Duration::from_millis(17_000)).unwrap();
        assert_eq!((b.lab().reads, b.lab().sent.len()), ([0; 2], 0));
        b.lab().registers = false;
        b.serve(Duration::from_millis(9000)).unwrap();
        assert_eq!(b.lab().sent, [(Slot::Two, 14), (Slot::One, 30)]);
    });
}

/// That is for the look which nobody has asked for. The user does not wait.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_choice_of_the_user_does_not_wait_for_a_registration() {
    with(|b, c, policy| {
        b.lab().registers = true;
        assert_eq!(c.choose(b, Slot::One, 6), Ok(()));
        assert_eq!(b.lab().sent, [(Slot::One, 6)]);
        assert_eq!(policy.profile.saved_networks(), Some([6, 30]));
    });
}

/// The service ends between the command and the answer, or between the answer
/// and the last reading. The next one makes the file and the modem agree.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_service_which_ends_inside_a_change_leaves_no_two_truths() {
    for (answers, on_file, commands) in [(1, 30, vec![(Slot::One, 30)]), (2, 14, vec![])] {
        let policy = Admission::bench();
        let held = {
            let bus = Fixture::new().unwrap();
            let mut b = Bench::new(&bus.owner, &policy).unwrap();
            let c = Client {
                bus: &bus.observer,
                owner: bus.owner.unique_name().to_string(),
            };
            b.lab().answers = answers;
            let call = c.call(&modem(Slot::One), MODEM, "SetCurrentModes");
            let serial = c.send(call.append1((14u32, 0u32)));
            b.serve(Duration::from_millis(300)).unwrap();
            assert!(c.take(serial, &mut 0).is_none());
            b.lab().held
        };
        assert_eq!(held, [14; 2]);
        assert_eq!(policy.profile.saved_networks(), Some([on_file, 30]));
        let bus = Fixture::new().unwrap();
        let mut b = Bench::new(&bus.owner, &policy).unwrap();
        b.lab().held = held;
        for _ in 0..4 {
            b.m.controls.look_due();
            b.serve(Duration::from_millis(200)).unwrap();
        }
        assert_eq!(b.lab().sent, commands);
        assert_eq!(b.lab().held, [on_file, 14]);
        assert_eq!(policy.profile.saved_networks(), Some([on_file, 30]));
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_refused_mode_leaves_the_earlier_choice() {
    with(|b, c, policy| {
        // The data line: the modem says yes and keeps the old mode.
        b.lab().answer = Some(false);
        let call = c.call(&modem(Slot::One), MODEM, "SetCurrentModes");
        let serial = c.send(call.append1((14u32, 0u32)));
        b.serve(Duration::from_millis(2600)).unwrap();
        let reply = c.take(serial, &mut 0).unwrap();
        assert_eq!(reply.err().as_deref(), Some(FAILED));
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        let s = c.status(b, Slot::One);
        assert_eq!(number(&s, "mode_selected"), Some(30));
        assert_eq!(number(&s, "mode_allowed"), Some(30));
        assert_eq!(word(&s, "mode_result"), Some("refused"));
        assert_eq!(events(&s)[0], "mode-refused");
        // The other line: the modem refuses the command itself.
        b.lab().refuse = true;
        assert_eq!(c.choose(b, Slot::Two, 6), Err(FAILED.into()));
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        assert_eq!(b.lab().sent, [(Slot::One, 14), (Slot::Two, 6)]);
        (b.lab().refuse, b.lab().answer) = (false, Some(true));
        c.choose(b, Slot::Two, 6).unwrap();
        let s = c.status(b, Slot::Two);
        assert_eq!(number(&s, "mode_allowed"), Some(6));
        assert_eq!(word(&s, "ims_reason"), None);
        b.ims(Slot::Two, "no-connection").unwrap();
        let s = c.status(b, Slot::Two);
        assert_eq!(word(&s, "ims_reason"), Some("network-mode"));
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_call_during_the_change_and_a_removed_card_end_it_safely() {
    with(|b, c, policy| {
        let ask = |b: &mut Bench<'_>, modes: u32| {
            let call = c.call(&modem(Slot::One), MODEM, "SetCurrentModes");
            let serial = c.send(call.append1((modes, 0u32)));
            b.serve(Duration::from_millis(200)).unwrap();
            serial
        };
        // The first reading never comes, so nothing was sent or saved.
        b.lab().answer = None;
        let serial = ask(b, 14);
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        b.call(Slot::Two, true).unwrap();
        b.serve(Duration::from_millis(200)).unwrap();
        let reply = c.take(serial, &mut 0).unwrap();
        assert_eq!(reply.err().as_deref(), Some(IN_PROGRESS));
        assert!(b.lab().sent.is_empty());
        let s = c.status(b, Slot::One);
        assert_eq!(number(&s, "mode_pending"), Some(14));
        // The present choice cancels the waiting one.
        b.lab().answer = Some(true);
        c.choose(b, Slot::One, 30).unwrap();
        assert_eq!(number(&c.status(b, Slot::One), "mode_pending"), None);
        assert_eq!(c.choose(b, Slot::One, 14), Err(IN_PROGRESS.into()));
        b.swap(Slot::One).unwrap();
        b.call(Slot::Two, false).unwrap();
        b.serve(Duration::from_millis(3000)).unwrap();
        assert!(b.lab().sent.is_empty());
        let s = c.status(b, Slot::One);
        assert_eq!(number(&s, "mode_pending"), None);
        assert_eq!(number(&s, "mode_selected"), Some(30));
        // The card goes in the middle of a change: refused, not saved.
        b.lab().answer = None;
        let serial = ask(b, 14);
        b.swap(Slot::One).unwrap();
        b.serve(Duration::from_millis(100)).unwrap();
        assert!(c.take(serial, &mut 0).unwrap().is_err());
        assert_eq!(policy.profile.saved_networks(), Some([30; 2]));
        assert_eq!(word(&c.status(b, Slot::One), "mode_result"), None);
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_reader_is_told_of_a_change_once_and_strangers_get_nothing() {
    let bus = Fixture::new().unwrap();
    let policy = Admission::bench();
    let mut b = Bench::new(&bus.owner, &policy).unwrap();
    let c = Client {
        bus: &bus.observer,
        owner: bus.owner.unique_name().to_string(),
    };
    b.serve(Duration::from_millis(100)).unwrap();
    bus.observer
        .add_match_no_cb("type='signal',member='LineStatusChanged'")
        .unwrap();
    let count = |b: &mut Bench<'_>| {
        let mut signals = 0;
        b.serve(Duration::from_millis(300)).unwrap();
        assert!(c.take(u32::MAX, &mut signals).is_none());
        signals
    };
    assert_eq!(count(&mut b), 0);
    b.ims(Slot::One, "silent").unwrap();
    assert_eq!(count(&mut b), 1);
    assert_eq!(count(&mut b), 0);
    let bad = c.call(ROOT, EXT, "GetLineStatus").append1(1u32);
    assert!(c.ask(&mut b, bad).is_err());
    // No key can carry a number or an address.
    for slot in Slot::ALL {
        for (key, field) in c.status(&mut b, slot) {
            if let Some(text) = field.0.as_str() {
                assert!(
                    text.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'),
                    "{key}"
                );
            }
        }
    }
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn an_own_number_belongs_to_its_card_only() {
    use crate::bus::{Managed, OM};
    with(|b, c, _| {
        let numbers = |b: &mut Bench<'_>| {
            let all = c.call(ROOT, OM, "GetManagedObjects");
            let all: Managed = c.ask(b, all).unwrap().read1().unwrap();
            Slot::ALL.map(|slot| {
                let list = all.get(&modem(slot))?[MODEM]["OwnNumbers"].0.as_iter()?;
                Some(
                    list.map(|n| n.as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                )
            })
        };
        let none = Some(vec![]);
        assert_eq!(numbers(b), [none.clone(), none.clone()]);
        let owner = b.m.backend.line(Slot::Two).owner;
        b.m.books.own_for_test(owner, "+1555010");
        assert_eq!(numbers(b), [none.clone(), Some(vec!["+1555010".into()])]);
        b.swap(Slot::Two).unwrap();
        assert_eq!(numbers(b), [none.clone(), none]);
    });
}

#[cfg(feature = "swu")]
#[path = "wifi_calling_tests.rs"]
mod wifi_calling_tests;

/// A server for the real Settings: A22X_BENCH_BUS is its private bus, and
/// each line on standard input changes what the modem reports.
#[test]
#[ignore = "started by settings_status.py with a private bus"]
fn serve_a_private_bus() {
    use std::io::BufRead;
    let address = std::env::var("A22X_BENCH_BUS").unwrap();
    assert!(address.starts_with("unix:path=/tmp/"));
    let bus = mm_wait::connect(&address).unwrap();
    let policy = Admission::bench();
    let mut b = Bench::new(&bus, &policy).unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(|l| l.ok()) {
            if send.send(line).is_err() {
                return;
            }
        }
    });
    eprintln!("@ready");
    loop {
        b.serve(Duration::from_millis(20)).unwrap();
        let line = match lines.try_recv() {
            Ok(line) => line,
            Err(std::sync::mpsc::TryRecvError::Empty) => continue,
            Err(_) => return,
        };
        let words: Vec<&str> = line.split(' ').collect();
        let slot = |n: &str| Slot::ALL[usize::from(n == "2")];
        match words[..] {
            ["ims", n, word] => b.ims(slot(n), word).unwrap(),
            ["call", _, "active"] => b.answer().unwrap(),
            ["call", n, on] => b.call(slot(n), on == "on").unwrap(),
            ["talk", n] => b.answered(slot(n)).unwrap(),
            ["free", on] => b.lab().free = [on == "on"; 2],
            ["answer", word] => {
                b.lab().answer = match word {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                }
            }
            ["event", n, name] => {
                let owner = b.m.backend.line(slot(n)).owner;
                let name = a22x_line_services::notice::parse(&[name.parse().unwrap()]);
                b.m.line_event(owner, name.unwrap().name());
            }
            ["radio", n, state] => b
                .lines(|l| {
                    let r = l[slot(n) as usize].as_mut().unwrap();
                    (r.status, r.registration, r.access) = match state {
                        "roaming" => (LineState::Roaming, 5, 1 << 14),
                        "denied" => (LineState::Searching, 3, 0),
                        "3g" => (LineState::Home, 1, 1 << 5),
                        "nr" => (LineState::Home, 1, 1 << 14 | 1 << 15),
                        _ => (LineState::Home, 1, 1 << 14),
                    };
                })
                .unwrap(),
            ["own", n, number] => {
                let owner = b.m.backend.line(slot(n)).owner;
                b.m.books.own_for_test(owner, number);
                b.m.book_changed(slot(n)).unwrap();
            }
            ["swap", n] => b.swap(slot(n)).unwrap(),
            #[cfg(feature = "swu")]
            ["wifi", n, word] => b.wifi(slot(n), word).unwrap(),
            _ => panic!("bench command"),
        }
        b.serve(Duration::from_millis(60)).unwrap();
        eprintln!(
            "@{:?} {:?}",
            policy.profile.saved_networks().unwrap(),
            b.lab().sent
        );
    }
}

fn without_network(b: &mut Bench<'_>) {
    use a22x_telephony::subscription::LineState;
    b.lines(|lines| {
        for r in lines.iter_mut().flatten() {
            (r.status, r.registration, r.access) = (LineState::Searching, 2, 0);
            // As the modem tells it, without what this service adds.
            (r.packet, r.circuit, r.modem_state) = (0, false, None);
        }
    })
    .unwrap();
}

/// What a dialer does through ModemManager's own interface: CreateCall, then
/// Start. The names of the refusals, or None.
fn dial(c: &Client<'_>, b: &mut Bench<'_>, slot: Slot, number: &str) -> [Option<String>; 2] {
    match create(c, b, slot, number) {
        Err(why) => [Some(why), None],
        Ok(path) => [None, c.ask(b, c.call(&path, CALL, "Start")).err()],
    }
}

fn create(
    c: &Client<'_>,
    b: &mut Bench<'_>,
    slot: Slot,
    number: &str,
) -> std::result::Result<ObjectPath, String> {
    let mut fields = dbus::arg::PropMap::new();
    fields.insert(
        "number".into(),
        dbus::arg::Variant(Box::new(number.to_owned())),
    );
    let request = c.call(&modem(slot), VOICE, "CreateCall").append1(fields);
    let reply = c.ask(b, request)?;
    Ok(reply.read1::<ObjectPath>().unwrap())
}

/// Nothing is dialed here: the lines have no network, and there is no modem.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn only_a_call_for_help_ends_flight_mode() {
    with(|b, c, policy| {
        let marker = policy.profile.root.join("run/a22x-radio-off");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        without_network(b);
        for slot in Slot::ALL {
            b.dialer(slot).unwrap();
            // Without flight mode there is nothing to end. A call for help has
            // its draft and gives the network some seconds to come back.
            assert!(dial(c, b, slot, "0008")[0].is_some());
            for number in ["112", "110"] {
                let path = create(c, b, slot, number).expect(number);
                let start = c.send(c.call(&path, CALL, "Start"));
                for _ in 0..5 {
                    b.serve(Duration::from_millis(30)).unwrap();
                    assert!(!b.starts_later(slot));
                    assert!(c.take(start, &mut 0).is_none(), "{number}");
                }
                // Hung up, it has its answer, and it was never dialed.
                c.send(c.call(&path, CALL, "Hangup"));
                let mut answer = None;
                for _ in 0..20 {
                    b.serve(Duration::from_millis(30)).unwrap();
                    assert!(!b.starts_later(slot));
                    answer = answer.or(c.take(start, &mut 0));
                }
                assert!(answer.unwrap().is_err(), "{number}");
            }
            std::fs::write(&marker, "").unwrap();
            b.flight_seen();
            assert!(dial(c, b, slot, "0008")[0].is_some());
            for number in ["112", "110"] {
                assert_eq!(dial(c, b, slot, number), [None, None], "{number}");
                // It waits for the network, and a second one does not start.
                assert!(b.starts_later(slot) && b.starts_later(slot));
                assert!(dial(c, b, slot, number)[0].is_some());
                b.forget_call().unwrap();
            }
            std::fs::remove_file(&marker).unwrap();
            b.flight_seen();
        }
    });
}

/// Two cards, one in either slot or none, each open, locked or blocked for good,
/// and flight mode. Nothing is dialed here: there is no modem.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_call_for_help_leaves_flight_mode_with_any_cards() {
    use a22x_profile_native::Status::{self, Blocked, Pin, Puk, Ready};
    const CARDS: [Option<Status>; 5] = [None, Some(Ready), Some(Pin), Some(Puk), Some(Blocked)];
    for one in CARDS {
        for two in CARDS {
            for number in ["112", "110"] {
                with(|b, c, policy| {
                    let cards = [one, two];
                    let marker = policy.profile.root.join("run/a22x-radio-off");
                    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
                    std::fs::write(&marker, "").unwrap();
                    // An open card is the way, then a locked one, then the
                    // modem without any card.
                    let ways: Vec<_> = Slot::ALL
                        .into_iter()
                        .filter(|&s| match cards.contains(&Some(Ready)) {
                            true => cards[s as usize] == Some(Ready),
                            false if cards == [None; 2] => s == Slot::One,
                            false => cards[s as usize].is_some(),
                        })
                        .collect();
                    let slot = *ways.last().unwrap();
                    b.cards(cards, slot).unwrap();
                    b.flight_read();
                    let start = 1_000_000_000_000;
                    assert_eq!(b.m.controls.flight_radio(true, start), None);
                    for at in Slot::ALL {
                        let case = format!("{cards:?} {number} {at:?}");
                        // Any other number leaves the radio alone.
                        assert!(dial(c, b, at, "0008")[0].is_some(), "{case}");
                        assert_eq!(b.m.controls.flight_radio(true, start + 1), None);
                        if !ways.contains(&at) {
                            assert!(dial(c, b, at, number)[0].is_some(), "{case}");
                        }
                    }
                    assert_eq!(b.m.controls.flight_radio(true, start + 2), None);
                    let case = format!("{cards:?} {number} {slot:?}");
                    assert_eq!(dial(c, b, slot, number), [None, None], "{case}");
                    // The radio comes on, though no switch has moved, and stays.
                    let on = b.m.controls.flight_radio(true, start + 3);
                    assert_eq!(on, Some(true), "{case}");
                    assert!(b.starts_later(slot) && b.starts_later(slot), "{case}");
                    // Not one step towards the modem before that.
                    b.m.work.start_stage = "";
                    std::fs::remove_file(&marker).unwrap();
                    b.flight_read();
                    assert_eq!(b.m.controls.flight_radio(false, start + 4), None);
                    // It goes out once, when the radio has had its time.
                    assert!(b.starts_later(slot), "{case}");
                    assert_eq!(b.m.work.start_stage, "", "{case}");
                    // Then it is handed over. The modem of this bench takes
                    // nothing, so the call goes on asking for its one minute.
                    b.m.radio_settled();
                    let _ = b.starts_later(slot);
                    assert_eq!(b.m.work.start_stage, "circuit handoff", "{case}");
                });
            }
        }
    }
}

/// After flight mode only the other card finds a network. The call ends with
/// an error before it was dialed, so that the dialer can ask the other line.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_call_for_help_does_not_wait_in_vain_beside_a_line_with_a_network() {
    with(|b, c, policy| {
        let marker = policy.profile.root.join("run/a22x-radio-off");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        for slot in Slot::ALL {
            let other = Slot::ALL[1 - slot as usize];
            without_network(b);
            b.dialer(slot).unwrap();
            std::fs::write(&marker, "").unwrap();
            b.flight_seen();
            assert_eq!(dial(c, b, slot, "112"), [None, None]);
            // Neither line has one: the call waits.
            assert!(b.starts_later(slot));
            b.m.other_waited();
            assert!(b.starts_later(slot));
            b.lines(|lines| {
                let line = lines[other as usize].as_mut().unwrap();
                line.status = a22x_telephony::subscription::LineState::Home;
                line.registration = 1;
            })
            .unwrap();
            // The chosen line keeps its lead, and no longer than that.
            assert!(b.starts_later(slot) && b.starts_later(slot));
            b.m.other_waited();
            assert!(!b.starts_later(slot));
            assert!(b.m.work.no_foreground_call(&b.m.backend));
            std::fs::remove_file(&marker).unwrap();
            b.flight_seen();
        }
    });
}

/// The lines have something to renew after flight mode. On 25.12. SIM2 was
/// published anew just when SIM1 had given the call up, and lost its draft.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn no_line_is_published_anew_around_a_call_for_help() {
    const S: u64 = 1_000_000_000;
    with(|b, c, policy| {
        let marker = policy.profile.root.join("run/a22x-radio-off");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        for (slot, number) in [(Slot::One, "112"), (Slot::Two, "110")] {
            let other = Slot::ALL[1 - slot as usize];
            b.dialer(slot).unwrap();
            b.m.help_forgotten();
            let now = || crate::engine::boottime().unwrap();
            // An ordinary call holds the lines as long as it is there.
            let owner = b.m.backend.line(slot).owner;
            let call =
                b.m.backend
                    .create_call(
                        a22x_telephony::subscription::Selection::Explicit(slot),
                        "0008".into(),
                    )
                    .unwrap();
            b.m.live.ask_renewal(now());
            assert_eq!(b.m.renewals_due(now()), [false; 2]);
            b.m.backend.refuse_draft(owner, call).unwrap();
            assert_eq!(b.m.renewals_due(now()), [true; 2]);

            without_network(b);
            std::fs::write(&marker, "").unwrap();
            b.flight_seen();
            assert_eq!(dial(c, b, slot, number), [None, None]);
            b.m.live.ask_renewal(now());
            assert_eq!(b.m.renewals_due(now()), [false; 2]);
            b.lines(|lines| {
                let line = lines[other as usize].as_mut().unwrap();
                line.status = a22x_telephony::subscription::LineState::Home;
                line.registration = 1;
            })
            .unwrap();
            assert!(b.starts_later(slot));
            b.m.other_waited();
            assert!(!b.starts_later(slot));
            assert!(b.m.work.no_foreground_call(&b.m.backend));
            // Given up here. The dialer asks the other line only now.
            let ended = now();
            assert!(b.m.work.help_rest);
            let owner = b.m.backend.line(other).owner;
            for after in [0, S, 29 * S] {
                assert_eq!(b.m.renewals_due(ended + after), [false; 2], "{after}");
            }
            assert_eq!(b.m.backend.line(other).owner, owner);
            assert!(b.m.help_deadline().is_some_and(|at| at <= ended + 30 * S));
            // It was kept, and it is done once.
            assert_eq!(b.m.renewals_due(ended + 30 * S), [true; 2]);
            assert_eq!(b.m.renewals_due(ended + 31 * S), [false; 2]);
            assert!(!b.m.work.help_rest && b.m.help_deadline().is_none());
            std::fs::remove_file(&marker).unwrap();
            b.flight_seen();
        }
    });
}

/// Flight mode with Wi-Fi, or a cellar without a mobile network.
#[cfg(feature = "swu")]
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_line_which_is_registered_over_wifi_alone_is_in_service() {
    with(|b, c, _| {
        for slot in Slot::ALL {
            without_network(b);
            let state = |b: &Bench<'_>| {
                let line = b.m.backend.line(slot);
                // Everybody else sees the mobile radio as it is.
                assert!(!line.state.registered());
                b.m.backend.in_service(line.owner)
            };
            assert!(!state(b));
            b.wifi(slot, "registered").unwrap();
            without_network(b);
            assert!(state(b));
            let ask = |iface: &str, name: &str| {
                c.call(&modem(slot), crate::bus::PROPS, "Get")
                    .append2(iface.to_owned(), name.to_owned())
            };
            let told = c.ask(b, ask(MODEM, "State")).unwrap();
            let told = told.read1::<dbus::arg::Variant<i32>>().unwrap();
            assert_eq!(told.0, 8);
            // ModemManager's own way: the draft of an ordinary call.
            b.dialer(slot).unwrap();
            // On SIM2 it needs the client of its operator, which is not in this
            // laboratory: see a_line_with_wifi_alone_dials_over_ims.
            let [create, _] = dial(c, b, slot, "0008");
            assert_eq!(create.is_none(), slot == Slot::One, "{create:?}");
            // The mobile radio itself has no network, and nobody says so.
            assert_eq!(word(&c.status(b, slot), "service"), Some("searching"));
            b.wifi(slot, "lost").unwrap();
            without_network(b);
            assert!(!state(b));
        }
    });
}
