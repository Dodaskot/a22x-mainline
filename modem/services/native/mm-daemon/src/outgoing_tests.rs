//! Private bus and private datagram. Every dial would be one datagram, so
//! the peer socket counts what the modem could have seen.
use super::super::{modem, MM, VOICE};
use super::*;
use crate::source::Radio;
use crate::{
    mm_wait, ownership, startup_tests,
    transport::Configuration,
    voice_fixture::{cs, gate, ims, Event as Voice, E, N},
};
use a22x_profile_home::Reach;
use a22x_telephony::{backend::State, subscription::LineState};
use dbus::channel::Sender;
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::UnixDatagram,
    },
    time::Duration,
};

const FAILED: State = State::Call(CallState::Ended, Reason::Failed);

struct Bench<'a> {
    m: Manager<'a>,
    bus: &'a startup_tests::Fixture,
    peer: &'a UnixDatagram,
    /// Signals which the client got before its last answer.
    before: Vec<String>,
}

impl Bench<'_> {
    /// Send from the client and let the service take exactly this request.
    fn send(&mut self, m: Message) -> Result<u32> {
        let serial = self.bus.observer.send(m).map_err(|_| "client")?;
        self.bus.observer.channel().flush();
        let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
        loop {
            let (msg, _) = mm_wait::wait(self.bus.owner.channel(), until, &[])?;
            let msg = msg.ok_or("private bus timeout")?;
            if msg.get_serial() == Some(serial) && msg.msg_type() == MessageType::MethodCall {
                self.m.accept(msg)?;
                return Ok(serial);
            }
        }
    }
    fn call(&mut self, id: Id, member: &str) -> Result<u32> {
        let path = super::super::publish::call_path(id);
        self.send(Message::new_method_call(MM, path, CALL, member)?)
    }
    /// None: the client still waits for its answer.
    fn reply(&mut self, serial: u32) -> Result<Option<std::result::Result<Message, String>>> {
        self.bus
            .owner
            .send(Message::new_signal("/marker", "test.Marker", "Done")?)
            .map_err(|_| "marker")?;
        self.bus.owner.channel().flush();
        let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
        let mut found = None;
        self.before.clear();
        loop {
            let (msg, _) = mm_wait::wait(self.bus.observer.channel(), until, &[])?;
            let mut msg = msg.ok_or("private signal timeout")?;
            if msg.member().as_deref() == Some("Done") {
                return Ok(found);
            }
            if msg.msg_type() == MessageType::Signal && found.is_none() {
                self.before.push(msg.member().unwrap().to_string());
            }
            if msg.get_reply_serial() == Some(serial) {
                assert!(found.is_none(), "one request, one answer");
                let error = msg.as_result().err().map(|e| e.name().unwrap().to_owned());
                found = Some(match error {
                    Some(name) => Err(name),
                    None => Ok(msg),
                });
            }
        }
    }
    fn create(&mut self, slot: Slot) -> Result<Id> {
        self.create_to(slot, "0000001")
    }
    fn create_to(&mut self, slot: Slot, to: &str) -> Result<Id> {
        let mut number = dbus::arg::PropMap::new();
        number.insert(
            "number".into(),
            dbus::arg::Variant(Box::new(to.to_string())),
        );
        let request = Message::new_method_call(MM, modem(slot), VOICE, "CreateCall")?;
        let serial = self.send(request.append1(number))?;
        self.reply(serial)?
            .ok_or("no answer")?
            .map_err(|e| format!("create {e}"))?;
        let (owner, id) = self.m.work.untouched_draft(&self.m.backend).unwrap();
        assert_eq!(owner.slot, slot);
        Ok(id)
    }
    /// The turn of the service without its sources.
    fn turn(&mut self) -> Result<()> {
        self.m.outgoing_turn()?;
        self.m.publish()
    }
    fn state(&self, id: Id) -> State {
        self.m.backend.object(id).unwrap().state
    }
    fn dials(&self) -> usize {
        let mut frame = [0; 64];
        std::iter::from_fn(|| self.peer.recv(&mut frame).ok().map(|_| frame[8]))
            .filter(|&op| op == 1)
            .count()
    }
    /// The reservation of an IMS call on this line which has not ended yet.
    fn earlier_call(&mut self, slot: Slot, open: bool) {
        let owner = self.m.backend.line(slot).owner;
        self.m.work.earlier_ims_call(open.then_some(owner), slot);
    }
    /// An answered incoming IMS call which the network ends by itself. An
    /// offer inside the dialog has no event of its own up here.
    fn ended_by_network(&mut self, slot: Slot) {
        let binding = self.m.backend.line(slot).owner;
        let mut now = 0;
        for kind in [
            N::Publish(E::Ready),
            N::Voice(E::Incoming(Some("+5555".into()))),
            N::Voice(E::Ended("remote".into())),
        ] {
            now += 1;
            let notice = ims::Notice {
                binding,
                serial: None,
                operation: None,
                kind,
            };
            let update = self
                .m
                .work
                .voice
                .observe(&mut self.m.backend, binding, now, Voice::Ims(&notice))
                .unwrap();
            self.m.work.voice_update(update).unwrap();
        }
        assert!(!self.m.work.voice.owns_ims());
    }
}

fn bench(check: impl Fn(&mut Bench<'_>, Slot) -> Result<()>) -> Result<()> {
    for slot in Slot::ALL {
        let bus = startup_tests::Fixture::new()?;
        ownership::claim(&bus.owner, &[MM], None)?;
        bus.observer.add_match_no_cb(&format!(
            "type='signal',sender='{}'",
            bus.owner.unique_name()
        ))?;
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("o{}-{n}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let peer = UnixDatagram::bind(root.join("peer.sock"))?;
        peer.set_nonblocking(true)?;
        fs::set_permissions(root.join("peer.sock"), fs::Permissions::from_mode(0o600))?;
        let mut m = Manager::new(
            &bus.owner,
            fs::metadata(&root)?.uid(),
            Some(Configuration::Datagram(&root)),
            None,
            41_333_789_012,
        )?;
        m.update(startup_tests::ready(), false)?;
        m.work.voice.set_gate(gate());
        m.publish()?;
        let mut bench = Bench {
            m,
            bus: &bus,
            peer: &peer,
            before: vec![],
        };
        check(&mut bench, slot)?;
        drop(bench);
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}

#[test]
fn a_draft_whose_start_never_comes_releases_the_conversation() -> Result<()> {
    bench(|t, slot| {
        t.ended_by_network(slot);
        t.m.publish()?;
        let id = t.create(slot)?;
        // A client reads the lines again while its CreateCall is answered.
        // GNOME Calls took its own reading for a lost line and stopped here.
        for name in ["CallAdded", "Changed"] {
            assert!(t.before.iter().any(|m| m == name), "{name} comes first");
        }
        for _ in 0..3 {
            t.turn()?;
            assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
            assert!(!t.m.work.no_foreground_call(&t.m.backend));
        }
        t.m.outgoing.seen.as_mut().unwrap().until_ns = 1;
        t.turn()?;
        assert_eq!(t.state(id), FAILED);
        assert!(t.m.work.no_foreground_call(&t.m.backend));
        assert_eq!(t.dials(), 0);
        // A Start that comes too late is refused and named, never dialed.
        let request =
            Message::new_method_call(MM, super::super::publish::call_path(id), CALL, "Start")?;
        assert_eq!(dials(&request), Some("Start"));
        let late = t.send(request)?;
        assert!(t.reply(late)?.unwrap().is_err());
        t.turn()?;
        assert_eq!(t.dials(), 0);
        // The lines are free: the next call goes out at once, and once.
        let next = t.create(slot)?;
        let serial = t.call(next, "Start")?;
        assert_eq!(t.dials(), 1);
        assert!(t.reply(serial)?.is_none());
        Ok(())
    })
}

#[test]
fn a_start_waits_for_a_passing_condition_and_dials_once() -> Result<()> {
    bench(|t, slot| {
        t.ended_by_network(slot);
        let id = t.create(slot)?;
        t.earlier_call(slot, true);
        let serial = t.call(id, "Start")?;
        for _ in 0..3 {
            t.turn()?;
            assert!(t.reply(serial)?.is_none());
            assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
        }
        // An impatient second Start neither dials nor replaces the first.
        let second = t.call(id, "Start")?;
        assert!(t
            .reply(second)?
            .unwrap()
            .unwrap_err()
            .ends_with("InProgress"));
        assert_eq!(t.dials(), 0);
        t.earlier_call(slot, false);
        t.turn()?;
        assert_eq!(t.dials(), 1);
        assert!(t.m.outgoing.held.is_none());
        for _ in 0..3 {
            t.turn()?;
        }
        assert_eq!(t.dials(), 0);
        Ok(())
    })
}

/// SIM1, 24.12.2026: the next call began on the rest of the last one, and the
/// modem stopped for both cards. The sound begins with "dialing", so the
/// Start itself waits, on either card and for a circuit call as well.
#[test]
fn a_start_waits_until_the_sound_of_the_last_call_is_closed() -> Result<()> {
    for left in Slot::ALL {
        for closed in [true, false] {
            bench(|t, slot| {
                let id = t.create(slot)?;
                t.m.work.sound_model[left as usize] = Some(true);
                let serial = t.call(id, "Start")?;
                for _ in 0..3 {
                    t.turn()?;
                    assert!(t.reply(serial)?.is_none());
                    assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
                }
                let second = t.call(id, "Start")?;
                assert!(t.reply(second)?.unwrap().is_err());
                assert_eq!(t.dials(), 0);
                if closed {
                    t.m.work.sound_model[left as usize] = None;
                    t.turn()?;
                    assert_eq!(t.dials(), 1);
                    t.turn()?;
                    assert_eq!(t.dials(), 0);
                    assert!(t.m.outgoing.closing.is_none());
                    return Ok(());
                }
                // It cannot be closed. The caller hears so, and the modem
                // hears nothing.
                t.m.outgoing.closing.as_mut().unwrap().1 -= CLOSE_NS;
                t.turn()?;
                assert!(t.reply(serial)?.unwrap().is_err());
                assert_eq!((t.state(id), t.dials()), (FAILED, 0));
                // The next one has its own time.
                let next = t.create(slot)?;
                let serial = t.call(next, "Start")?;
                assert!(t.reply(serial)?.is_none());
                t.m.work.sound_model[left as usize] = None;
                t.turn()?;
                assert_eq!(t.dials(), 1);
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// A call for help waits as long, and then goes out all the same.
#[test]
fn a_call_for_help_does_not_end_at_an_open_sound() -> Result<()> {
    for number in ["112", "110"] {
        bench(|t, slot| {
            let id = t.create_to(slot, number)?;
            t.m.work.sound_model = [Some(true); 2];
            let serial = t.call(id, "Start")?;
            t.turn()?;
            assert!(t.reply(serial)?.is_none());
            assert_eq!(t.dials(), 0);
            t.m.outgoing.closing.as_mut().unwrap().1 -= CLOSE_NS;
            t.turn()?;
            assert_eq!(t.dials(), 1);
            assert_ne!(t.state(id), FAILED);
            Ok(())
        })?;
    }
    Ok(())
}

/// The whole way of a call for help beside a sound which cannot be closed:
/// left by its own card or by the other one, with one card alone, and at the
/// end of flight mode. The call which left it has just let go. One dial goes
/// out over the circuit, and none of it is a command of an IMS call.
#[test]
fn a_call_for_help_goes_over_the_circuit_beside_an_open_sound() -> Result<()> {
    for number in ["112", "110"] {
        for own in [true, false] {
            for alone in [false, true] {
                for flight in [false, true] {
                    if alone && !own {
                        continue;
                    }
                    let case = format!("{number} own={own} alone={alone} flight={flight}");
                    bench(|t, slot| {
                        let other = Slot::ALL[1 - slot as usize];
                        let left = if own { slot } else { other };
                        if alone {
                            let mut lines = startup_tests::ready();
                            lines[other as usize] = None;
                            t.m.update(lines, true)?;
                        }
                        let id = t.create_to(slot, number)?;
                        t.earlier_call(left, true);
                        t.m.work.sound_model[left as usize] = Some(true);
                        assert!(!t.m.work.sound_keeps_out(&t.m.backend, left), "{case}");
                        if flight {
                            // The second start, as soon as there is a network.
                            t.m.work.redial = Some(t.m.work.untouched_draft(&t.m.backend).unwrap());
                            t.turn()?;
                            assert_eq!(t.dials(), 0, "{case}");
                            t.earlier_call(left, false);
                        } else {
                            let serial = t.call(id, "Start")?;
                            t.turn()?;
                            assert!(t.reply(serial)?.is_none(), "{case}");
                            assert_eq!(t.dials(), 0, "{case}");
                            t.earlier_call(left, false);
                            t.turn()?;
                            let since = t.m.outgoing.closing.as_mut().unwrap();
                            since.1 -= CLOSE_NS;
                        }
                        t.turn()?;
                        assert_eq!(t.dials(), 1, "{case}");
                        assert_ne!(t.state(id), FAILED, "{case}");
                        for _ in 0..3 {
                            t.turn()?;
                        }
                        assert_eq!(t.dials(), 0, "{case}");
                        Ok(())
                    })?;
                }
            }
        }
    }
    Ok(())
}

/// The press is not lost while the last sound ends, and an ordinary one does
/// not wait even for one turn.
#[test]
fn an_answer_waits_for_the_end_of_the_last_sound() -> Result<()> {
    let answers = |t: &Bench<'_>| {
        let mut frame = [0; 64];
        std::iter::from_fn(|| t.peer.recv(&mut frame).ok().map(|_| frame[8]))
            .filter(|&op| op == 2)
            .count()
    };
    for (left, ends) in [(false, true), (true, true), (true, false)] {
        bench(|t, slot| {
            caller(t, slot, false);
            t.turn()?;
            let id =
                t.m.backend
                    .objects()
                    .find(|o| matches!(o.state, State::Call(CallState::Incoming, _)))
                    .unwrap()
                    .id;
            t.m.work.sound_model[1 - slot as usize] = left.then_some(true);
            let serial = t.call(id, "Accept")?;
            if !left {
                assert_eq!(answers(t), 1, "at once");
                return Ok(());
            }
            for _ in 0..3 {
                t.turn()?;
                assert!(t.reply(serial)?.is_none());
                assert_eq!(answers(t), 0);
            }
            let second = t.call(id, "Accept")?;
            assert!(t.reply(second)?.unwrap().is_err());
            if ends {
                t.m.work.sound_model = [None; 2];
                t.turn()?;
                assert_eq!(answers(t), 1, "the first press");
                return Ok(());
            }
            t.m.outgoing.accept.as_mut().unwrap().1 = 1;
            t.turn()?;
            assert!(t.reply(serial)?.unwrap().is_err());
            assert_eq!(answers(t), 0);
            assert!(matches!(t.state(id), State::Call(CallState::Incoming, _)));
            // The person presses once more, and this time it works.
            t.m.work.sound_model = [None; 2];
            t.call(id, "Accept")?;
            assert_eq!(answers(t), 1);
            Ok(())
        })?;
    }
    Ok(())
}

/// Nobody is there to close it, or the modem has left LTE and with it every
/// such sound. A line does not lose its calls for that.
#[test]
fn a_sound_which_nobody_can_close_blocks_the_calls_only_for_a_while() -> Result<()> {
    bench(|t, slot| {
        let work = &mut t.m.work;
        let seconds = |n: u64| n * SECOND;
        // The modem lives: it has answered something else since.
        work.heard_ns = seconds(3);
        for (model, older, at, waits) in [
            (None, false, 1, false),
            (Some(true), false, 2, true),
            (Some(true), true, 3, false),
            (Some(false), false, 7, true),
            // The other SIM has waited long enough, whoever is there.
            (Some(false), false, 8, true),
            (Some(true), false, 31, true),
            (Some(true), false, 32, false),
            (Some(false), false, 33, false),
            (None, false, 34, false),
            // The next debt counts anew.
            (Some(false), false, 35, true),
            (None, false, 36, false),
        ] {
            work.sound_model[slot as usize] = model;
            work.watch_sound(slot, older, seconds(at));
            assert_eq!(work.sound_owed_by(slot), waits, "{at}");
            assert_eq!(work.sound_keeps(slot), waits, "{at}");
            let peer = Slot::ALL[1 - slot as usize];
            assert_eq!(
                work.sound_keeps(peer),
                waits && !(8..34).contains(&at),
                "{at}"
            );
        }
        Ok(())
    })
}

/// Live 24.12.2026: no row of the modem after the start, then its exception.
/// Time alone opens no new sound on either SIM. Once it was asked in vain both
/// lines say that it has stopped, and its first answer ends that.
#[test]
fn a_modem_which_answers_nothing_gets_no_new_sound_and_says_so() -> Result<()> {
    bench(|t, slot| {
        let peer = Slot::ALL[1 - slot as usize];
        let radio = Radio {
            owner: crate::source::Witness::Primary(0),
            card: a22x_profile_native::Status::Ready,
            status: LineState::Home,
            unlock: 1,
            registration: 1,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        };
        let shown =
            |t: &Bench| Slot::ALL.map(|s| t.m.radio_fields(s, radio, 8).network.state == -1);
        t.m.work.heard_ns = SECOND;
        t.m.work.sound_model[slot as usize] = Some(false);
        for (at, silent) in [(2, false), (8, false), (11, true), (40, true), (400, true)] {
            t.m.work.watch_sound(slot, false, at * SECOND);
            assert_eq!(t.m.work.asks(at * SECOND), at != 2, "{at}");
            if at != 2 {
                t.m.work.asked(at * SECOND);
                assert!(!t.m.work.asks(at * SECOND + SECOND / 2), "{at}");
            }
            assert!(
                t.m.work.sound_keeps(slot) && t.m.work.sound_keeps(peer),
                "{at}"
            );
            assert_eq!(t.m.work.modem_silent(), silent, "{at}");
            assert_eq!(shown(t), [silent; 2], "{at}");
        }
        t.m.work.heard_ns = 401 * SECOND;
        t.m.work.watch_sound(slot, false, 401 * SECOND);
        assert!(!t.m.work.sound_keeps(slot) && !t.m.work.sound_keeps(peer));
        assert!(!t.m.work.asks(500 * SECOND));
        assert_eq!(shown(t), [false; 2]);
        Ok(())
    })
}

/// On the bus: state and reason change together and for both modems, and both
/// come back with the first answer. The desktop needs the two of them.
#[test]
fn a_silent_modem_is_announced_with_its_reason_and_so_is_its_return() -> Result<()> {
    bench(|t, slot| {
        let mut changes = |t: &mut Bench<'_>| -> Result<Vec<(String, i64, i64)>> {
            t.turn()?;
            let marker = Message::new_signal("/marker", "test.Marker", "Done")?;
            t.bus.owner.send(marker).map_err(|_| "marker")?;
            t.bus.owner.channel().flush();
            let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
            let mut found = Vec::new();
            loop {
                let (msg, _) = mm_wait::wait(t.bus.observer.channel(), until, &[])?;
                let msg = msg.ok_or("private signal timeout")?;
                match msg.member().as_deref() {
                    Some("Done") => break,
                    Some("PropertiesChanged") => (),
                    _ => continue,
                }
                let (_, fields): (String, dbus::arg::PropMap) = msg.read2()?;
                let number = |name: &str| fields.get(name).and_then(|v| v.0.as_i64());
                if let (Some(state), Some(why)) = (number("State"), number("StateFailedReason")) {
                    found.push((msg.path().unwrap().to_string(), state, why));
                }
            }
            found.sort();
            Ok(found)
        };
        assert!(changes(t)?.is_empty());
        t.m.work.heard_ns = SECOND;
        t.m.work.sound_model[slot as usize] = Some(false);
        t.m.work.watch_sound(slot, false, 2 * SECOND);
        t.m.work.asked(3 * SECOND);
        t.m.work.watch_sound(slot, false, 9 * SECOND);
        let both = |state, why| {
            Slot::ALL
                .map(|s| (modem(s).to_string(), state, why))
                .to_vec()
        };
        assert_eq!(changes(t)?, both(-1, 1));
        assert!(changes(t)?.is_empty(), "said once");
        t.m.work.heard_ns = 10 * SECOND;
        t.m.work.watch_sound(slot, false, 11 * SECOND);
        let back = changes(t)?;
        assert_eq!(back.len(), 2);
        assert!(
            back.iter().all(|(_, state, why)| *state >= 0 && *why == 0),
            "{back:?}"
        );
        Ok(())
    })
}

/// Only an open sound makes a silence count. A conversation, the start of the
/// phone, another card and flight mode are quiet for as long as they like.
#[test]
fn a_quiet_modem_without_an_open_sound_has_not_stopped() -> Result<()> {
    bench(|t, slot| {
        let work = &mut t.m.work;
        // No row since the start of the phone, and commands all the time: a
        // start, or a conversation of an hour.
        work.heard_ns = 0;
        for at in 1..3600 {
            assert!(!work.asks(at * SECOND));
            work.watch_sound(slot, false, at * SECOND);
            assert!(!work.modem_silent() && !work.sound_keeps(slot), "{at}");
        }
        // The card with the open sound is pulled out, or its line on 2G.
        work.sound_model[slot as usize] = Some(false);
        work.watch_sound(slot, false, 4000 * SECOND);
        work.asked(4000 * SECOND);
        for at in 4001..4060 {
            work.watch_sound(slot, true, at * SECOND);
            assert!(!work.modem_silent() && !work.sound_keeps(slot), "{at}");
        }
        // Another card: the debt is gone with the old one.
        work.sound_model[slot as usize] = None;
        work.watch_sound(slot, false, 4060 * SECOND);
        // Flight mode with an open sound, and the first seconds behind it.
        work.sound_model[slot as usize] = Some(false);
        work.watch_sound(slot, false, 5000 * SECOND);
        work.asked(5000 * SECOND);
        work.flight = true;
        for at in 5001..5300 {
            work.watch_sound(slot, false, at * SECOND);
            assert!(!work.modem_silent() && !work.asks(at * SECOND), "{at}");
        }
        work.flight = false;
        work.watch_sound(slot, false, 5300 * SECOND);
        assert!(!work.modem_silent());
        work.asked(5300 * SECOND);
        work.watch_sound(slot, false, 5302 * SECOND);
        assert!(!work.modem_silent());
        work.watch_sound(slot, false, 5303 * SECOND);
        assert!(work.modem_silent());
        Ok(())
    })
}

#[test]
fn a_start_that_cannot_go_out_fails_visibly_in_bounded_time() -> Result<()> {
    bench(|t, slot| {
        let id = t.create(slot)?;
        t.earlier_call(slot, true);
        let serial = t.call(id, "Start")?;
        t.turn()?;
        assert!(t.reply(serial)?.is_none());
        t.m.outgoing.held.as_mut().unwrap().until_ns = 1;
        t.turn()?;
        assert!(t.reply(serial)?.unwrap().is_err());
        assert_eq!(t.state(id), FAILED);
        assert!(t.m.work.no_foreground_call(&t.m.backend));
        // The end of the earlier call later finds nothing left to dial.
        t.earlier_call(slot, false);
        t.turn()?;
        assert_eq!(t.dials(), 0);
        Ok(())
    })
}

/// A line without any network fails at once, as before.
#[test]
fn a_line_without_a_network_answers_at_once() -> Result<()> {
    bench(|t, slot| {
        let id = t.create(slot)?;
        let mut lines = startup_tests::ready();
        let line = lines[slot as usize].as_mut().unwrap();
        (line.status, line.registration) = (LineState::Searching, 2);
        t.m.update(lines, true)?;
        let serial = t.call(id, "Start")?;
        let error = t.reply(serial)?.unwrap().unwrap_err();
        assert!(error.ends_with("WrongState"));
        assert_eq!(t.state(id), FAILED);
        assert!(t.m.outgoing.held.is_none() && t.dials() == 0);
        Ok(())
    })
}

/// LTE goes and 2G comes some seconds later. A call from before, and one from
/// the moment between, wait for it and are dialed once.
#[test]
fn a_call_between_two_networks_waits_for_the_next_one() -> Result<()> {
    for before in [true, false] {
        for number in ["0000001", "112"] {
            bench(|t, slot| {
                let network = |t: &mut Bench<'_>, on: bool| {
                    let mut lines = startup_tests::ready();
                    let line = lines[slot as usize].as_mut().unwrap();
                    if on {
                        (line.access, line.circuit) = (1 << 4, true);
                    } else {
                        (line.status, line.registration) = (LineState::Searching, 2);
                        (line.access, line.circuit) = (0, false);
                    }
                    t.m.update(lines, true)
                };
                t.turn()?;
                let early = before.then(|| t.create_to(slot, number)).transpose()?;
                network(t, false)?;
                t.turn()?;
                let id = match early {
                    Some(id) => id,
                    None => t.create_to(slot, number)?,
                };
                let serial = t.call(id, "Start")?;
                for _ in 0..3 {
                    t.turn()?;
                    assert!(t.reply(serial)?.is_none());
                    assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
                    assert_eq!(t.dials(), 0);
                }
                network(t, true)?;
                t.turn()?;
                t.turn()?;
                assert_eq!(t.dials(), 1, "{number}");
                t.turn()?;
                assert_eq!(t.dials(), 0);
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// No network comes: the call fails after its time, and nothing was dialed.
#[test]
fn a_call_for_which_no_network_comes_fails_in_bounded_time() -> Result<()> {
    bench(|t, slot| {
        t.turn()?;
        let id = t.create(slot)?;
        let mut lines = startup_tests::ready();
        let line = lines[slot as usize].as_mut().unwrap();
        (line.status, line.registration) = (LineState::Searching, 2);
        t.m.update(lines, true)?;
        t.turn()?;
        let serial = t.call(id, "Start")?;
        t.turn()?;
        assert!(t.reply(serial)?.is_none());
        let held = t.m.outgoing.held.as_mut().unwrap();
        assert_eq!(held.until_ns - held.since_ns, CHANGE_NS);
        held.until_ns = 1;
        t.turn()?;
        assert!(t.reply(serial)?.unwrap().is_err());
        assert_eq!((t.state(id), t.dials()), (FAILED, 0));
        Ok(())
    })
}

#[test]
fn a_call_given_up_while_it_waits_is_never_dialed() -> Result<()> {
    for member in ["Hangup", "Delete"] {
        bench(|t, slot| {
            let id = t.create(slot)?;
            t.earlier_call(slot, true);
            let serial = t.call(id, "Start")?;
            let end = if member == "Hangup" {
                t.call(id, member)?
            } else {
                let path = super::super::publish::call_path(id);
                let request = Message::new_method_call(MM, modem(slot), VOICE, "DeleteCall")?;
                t.send(request.append1(path))?
            };
            assert!(t.reply(end)?.unwrap().is_ok());
            t.earlier_call(slot, false);
            t.turn()?;
            assert!(t
                .reply(serial)?
                .unwrap()
                .unwrap_err()
                .ends_with("Cancelled"));
            assert_eq!(t.dials(), 0);
            Ok(())
        })?;
    }
    Ok(())
}

/// A caller on either SIM against a call that was created but not dialed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Order {
    /// No Start at all.
    RingOnly,
    /// The Start is on the bus while the ring is handled.
    RingThenStart,
    /// The Start still waits for a passing condition.
    HeldStart,
    /// The Start was accepted first.
    StartThenRing,
}

#[test]
fn a_caller_and_a_start_at_the_same_time_never_both_win() -> Result<()> {
    use Order::*;
    for order in [RingOnly, RingThenStart, HeldStart, StartThenRing] {
        for same in [false, true] {
            bench(|t, slot| {
                let called = match (same, slot) {
                    (true, _) => slot,
                    (false, Slot::One) => Slot::Two,
                    (false, Slot::Two) => Slot::One,
                };
                let id = t.create(slot)?;
                t.turn()?;
                let mut serial = None;
                match order {
                    HeldStart => {
                        t.earlier_call(slot, true);
                        serial = Some(t.call(id, "Start")?);
                        t.earlier_call(slot, false);
                    }
                    StartThenRing => serial = Some(t.call(id, "Start")?),
                    _ => (),
                }
                assert_eq!(t.dials(), usize::from(order == StartThenRing));
                let owner = t.m.backend.line(called).owner;
                let now = crate::engine::boottime().unwrap();
                let ring = cs::wire::Frame::new(1, &[2, 2, 3]).unwrap();
                let update =
                    t.m.work
                        .voice
                        .observe(
                            &mut t.m.backend,
                            owner,
                            now,
                            Voice::Cs(cs::Event::Frame(ring)),
                        )
                        .unwrap();
                t.m.work.voice_update(update).unwrap();
                if order == RingThenStart {
                    serial = Some(t.call(id, "Start")?);
                }
                t.turn()?;
                let ringing: Vec<_> =
                    t.m.backend
                        .objects()
                        .filter(|o| matches!(o.state, State::Call(CallState::Incoming, _)))
                        .map(|o| o.owner)
                        .collect();
                if order == StartThenRing {
                    assert!(ringing.is_empty());
                    assert_ne!(t.state(id), FAILED);
                    assert!(t.reply(serial.unwrap())?.is_none());
                } else {
                    assert_eq!(ringing, [owner], "{order:?}");
                    assert_eq!(t.state(id), FAILED);
                    if let Some(serial) = serial {
                        assert!(t.reply(serial)?.unwrap().is_err());
                    }
                }
                for _ in 0..3 {
                    t.turn()?;
                }
                assert_eq!(t.dials(), 0, "nothing is dialed behind the caller");
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// A model only: the dial is one private datagram, no modem is there.
#[test]
fn a_waiting_emergency_start_survives_a_caller_and_goes_out_once() -> Result<()> {
    for same in [false, true] {
        for held in [false, true] {
            bench(|t, slot| {
                let called = if same == (slot == Slot::One) {
                    Slot::One
                } else {
                    Slot::Two
                };
                let id = t.create_to(slot, "112")?;
                t.turn()?;
                let mut serial = None;
                if held {
                    t.earlier_call(slot, true);
                    serial = Some(t.call(id, "Start")?);
                }
                let owner = t.m.backend.line(called).owner;
                let now = crate::engine::boottime().unwrap();
                let ring = cs::wire::Frame::new(1, &[2, 2, 3]).unwrap();
                let event = Voice::Cs(cs::Event::Frame(ring));
                let update =
                    t.m.work
                        .voice
                        .observe(&mut t.m.backend, owner, now, event)
                        .unwrap();
                t.m.work.voice_update(update).unwrap();
                t.turn()?;
                assert_ne!(t.state(id), FAILED);
                assert_eq!(t.dials(), 0);
                if held {
                    t.earlier_call(slot, false);
                } else {
                    serial = Some(t.call(id, "Start")?);
                }
                t.turn()?;
                assert_eq!(t.dials(), 1, "without a second request");
                assert!(t.reply(serial.unwrap())?.is_none());
                for _ in 0..3 {
                    t.turn()?;
                }
                assert_eq!(t.dials(), 0);
                Ok(())
            })?;
        }
    }
    Ok(())
}

const SECOND: u64 = 1_000_000_000;

/// How the other caller arrives while the emergency Start is held.
fn caller(t: &mut Bench<'_>, slot: Slot, ims_line: bool) {
    let owner = t.m.backend.line(slot).owner;
    let mut now = crate::engine::boottime().unwrap();
    let mut see = |t: &mut Bench<'_>, event: Voice<'_>| {
        now += 1;
        let voice = &mut t.m.work.voice;
        let update = voice.observe(&mut t.m.backend, owner, now, event).unwrap();
        let busy = update.automatic;
        t.m.work.voice_update(update).unwrap();
        busy
    };
    if !ims_line {
        let ring = cs::wire::Frame::new(1, &[2, 2, 3]).unwrap();
        assert_eq!(see(t, Voice::Cs(cs::Event::Frame(ring))), None);
        return;
    }
    for kind in [N::Publish(E::Ready), N::Voice(E::Incoming(None))] {
        let last = matches!(kind, N::Voice(_));
        let notice = ims::Notice {
            binding: owner,
            serial: None,
            operation: None,
            kind,
        };
        assert_eq!(see(t, Voice::Ims(&notice)).is_some(), last);
    }
}

/// The time since the first press, without waiting for it.
fn later(t: &mut Bench<'_>, seconds: u64) {
    t.m.outgoing.held.as_mut().unwrap().until_ns -= seconds * SECOND;
}

/// A model only, as above. `slot` dials, `called` is rung.
fn held_emergency(
    ims_line: bool,
    check: impl Fn(&mut Bench<'_>, Slot, Id, u32) -> Result<()>,
) -> Result<()> {
    for number in ["112", "110"] {
        for same in [false, true] {
            bench(|t, slot| {
                let called = if same == (slot == Slot::One) {
                    Slot::One
                } else {
                    Slot::Two
                };
                let id = t.create_to(slot, number)?;
                t.earlier_call(slot, true);
                let serial = t.call(id, "Start")?;
                caller(t, called, ims_line);
                t.turn()?;
                assert!(t.reply(serial)?.is_none());
                assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
                check(t, slot, id, serial)
            })?;
        }
    }
    Ok(())
}

fn goes_out_late_and_once(ims_line: bool) -> Result<()> {
    held_emergency(ims_line, |t, slot, id, serial| {
        // An ordinary number would have failed by now.
        later(t, 13);
        for _ in 0..3 {
            t.turn()?;
            assert!(t.reply(serial)?.is_none());
        }
        assert_eq!(t.dials(), 0);
        if ims_line {
            refuse_caller(t);
        }
        t.earlier_call(slot, false);
        t.turn()?;
        assert_eq!(t.dials(), 1, "in the very next turn");
        assert!(t.m.outgoing.held.is_none());
        assert_ne!(t.state(id), FAILED);
        for _ in 0..3 {
            t.turn()?;
        }
        assert_eq!(t.dials(), 0);
        Ok(())
    })
}

/// The busy answer of the daemon, written and ended.
fn refuse_caller(t: &mut Bench<'_>) {
    for slot in Slot::ALL {
        let owner = t.m.backend.line(slot).owner;
        let now = crate::engine::boottime().unwrap();
        let serial = t.m.work.next_serial().unwrap();
        let busy = a22x_voice_service::Request::Automatic(a22x_voice_service::Automatic::Busy);
        let voice = &mut t.m.work.voice;
        let Ok(update) = voice.prepare(&mut t.m.backend, owner, serial, now, busy) else {
            continue;
        };
        let Some(a22x_voice_service::Intent::Ims(token)) = update.intent else {
            panic!("expected a refusal");
        };
        let _ = voice.take_ims(&t.m.backend, token, now).unwrap();
        let done = Voice::Handoff {
            token,
            outcome: crate::voice_fixture::Outcome::Confirmed,
        };
        let _ = voice.observe(&mut t.m.backend, owner, now, done).unwrap();
        return;
    }
    panic!("nobody was refused");
}

#[test]
fn an_emergency_start_outlasts_a_circuit_caller() -> Result<()> {
    goes_out_late_and_once(false)
}

#[test]
fn an_emergency_start_outlasts_an_ims_caller() -> Result<()> {
    goes_out_late_and_once(true)
}

#[test]
fn an_emergency_start_ends_at_its_limit_and_on_request() -> Result<()> {
    for ims_line in [false, true] {
        for end in ["limit", "Hangup", "Delete"] {
            held_emergency(ims_line, |t, slot, id, serial| {
                match end {
                    "limit" => later(t, 15),
                    "Hangup" => {
                        let done = t.call(id, end)?;
                        assert!(t.reply(done)?.unwrap().is_ok());
                    }
                    _ => {
                        let path = super::super::publish::call_path(id);
                        let m = Message::new_method_call(MM, modem(slot), VOICE, "DeleteCall")?;
                        let done = t.send(m.append1(path))?;
                        assert!(t.reply(done)?.unwrap().is_ok());
                    }
                }
                // The way is free in the same moment. It is too late.
                t.earlier_call(slot, false);
                t.turn()?;
                let error = t.reply(serial)?.unwrap().unwrap_err();
                let code = if end == "limit" {
                    "Timeout"
                } else {
                    "Cancelled"
                };
                assert!(error.ends_with(code), "{end}: {error}");
                assert_eq!(t.dials(), 0);
                if end == "limit" {
                    assert_eq!(t.state(id), FAILED);
                }
                assert!(t.m.work.no_foreground_call(&t.m.backend));
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[test]
fn an_emergency_start_without_a_card_or_a_network_answers_at_once() -> Result<()> {
    for card in [false, true] {
        for waiting in [false, true] {
            bench(|t, slot| {
                let id = t.create_to(slot, "112")?;
                t.earlier_call(slot, true);
                let mut serial = None;
                if waiting {
                    serial = Some(t.call(id, "Start")?);
                    t.turn()?;
                    assert!(t.reply(serial.unwrap())?.is_none());
                }
                let mut lines = startup_tests::ready();
                let line = &mut lines[slot as usize];
                if card {
                    let line = line.as_mut().unwrap();
                    (line.status, line.registration) = (LineState::Searching, 2);
                    // For longer than the change from one network to another.
                    // The other card has one, so this line is not the way.
                    t.m.outgoing.served = [None, None];
                } else {
                    *line = None;
                }
                t.m.update(lines, true)?;
                let serial = match serial {
                    Some(serial) => serial,
                    None => t.call(id, "Start")?,
                };
                t.turn()?;
                assert!(t.reply(serial)?.unwrap().is_err());
                assert!(t.m.outgoing.held.is_none());
                t.earlier_call(slot, false);
                t.turn()?;
                assert_eq!(t.dials(), 0);
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// The ops which the modem could have seen: 1 is a dial, 3 a hangup, 9 a call
/// for help. Nothing leaves this process.
fn ops(t: &Bench<'_>) -> Vec<u8> {
    let mut frame = [0; 64];
    std::iter::from_fn(|| t.peer.recv(&mut frame).ok().map(|_| frame[8]))
        .filter(|op| matches!(op, 1 | 3 | 9))
        .collect()
}

/// Both cards are ready and none of them has a network.
fn unserved(t: &mut Bench<'_>, other: Option<Slot>) -> Result<()> {
    let mut lines = startup_tests::ready();
    for line in lines.iter_mut().flatten() {
        (line.status, line.registration) = (LineState::Searching, 2);
        (line.access, line.circuit) = (0, false);
        (line.packet, line.packet_code) = (0, None);
    }
    if let Some(gone) = other {
        lines[gone as usize] = None;
    }
    t.m.update(lines, true)?;
    t.m.outgoing.served = [None, None];
    t.turn()?;
    for (_, at) in t.m.outgoing.unserved.iter_mut().flatten() {
        *at = 0;
    }
    t.turn()
}

fn heard(t: &mut Bench<'_>, slot: Slot, reach: Reach) {
    let mut both = [Reach::Unknown; 2];
    both[slot as usize] = reach;
    t.m.hears(both);
}

/// What the client is told until now: the ends of calls with their causes,
/// whether the call is gone, and the error of its Start.
fn told(t: &mut Bench<'_>, start: Option<u32>) -> Result<(Vec<u32>, bool, Option<String>)> {
    let done = Message::new_signal("/marker", "test.Marker", "Done")?;
    t.bus.owner.send(done).map_err(|_| "marker")?;
    t.bus.owner.channel().flush();
    let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
    let (mut ends, mut gone, mut error) = (vec![], false, None);
    loop {
        let (msg, _) = mm_wait::wait(t.bus.observer.channel(), until, &[])?;
        let mut msg = msg.ok_or("private signal timeout")?;
        match msg.member().as_deref() {
            Some("Done") => return Ok((ends, gone, error)),
            Some("CallDeleted" | "InterfacesRemoved") => gone = true,
            Some("StateChanged") if msg.interface().as_deref() == Some(CALL) => {
                let (_, new, why) = msg.read3::<i32, i32, u32>()?;
                assert!(!gone, "nobody listens any more");
                ends.extend((new == CallState::Ended.mm()).then_some(why));
            }
            _ => (),
        }
        if start.is_some() && msg.get_reply_serial() == start {
            error = msg.as_result().err().map(|e| e.name().unwrap().to_owned());
        }
    }
}

/// The card is taken out, or the modem and this service end. A dialer asks
/// the other line only when it is certain that nothing was dialed.
#[test]
fn a_line_which_goes_ends_only_a_call_which_was_never_dialed() -> Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Call {
        Draft,
        /// Its Start was taken and waits.
        Held,
        /// Its Start is answered, and it waits for a network after flight mode.
        Flight,
        /// LTE was lost after the first start.
        Second,
        Dialed,
    }
    use Call::*;
    for number in ["112", "110", "0000001"] {
        for call in [Draft, Held, Flight, Second, Dialed] {
            for card in [true, false] {
                let case = format!("{number} {call:?} card={card}");
                bench(|t, slot| {
                    let other = Slot::ALL[1 - slot as usize];
                    let id = t.create_to(slot, number)?;
                    let draft = t.m.work.untouched_draft(&t.m.backend);
                    let mut start = None;
                    match call {
                        Draft => {}
                        Held => {
                            t.earlier_call(other, true);
                            t.m.work.sound_model[other as usize] = Some(true);
                            start = Some(t.call(id, "Start")?);
                            assert!(t.m.outgoing.held.is_some(), "{case}");
                        }
                        Flight | Second => {
                            t.m.work.redial = draft;
                            t.m.outgoing.flight_call = draft.filter(|_| call == Flight);
                        }
                        Dialed => {
                            start = Some(t.call(id, "Start")?);
                            assert_eq!(t.dials(), 1, "{case}");
                        }
                    }
                    t.m.publish()?;
                    // As long as the line is there nothing ends.
                    t.m.update(startup_tests::ready(), true)?;
                    let (ends, gone, error) = told(t, start)?;
                    assert!(ends.is_empty() && !gone && error.is_none(), "{case}");
                    if card {
                        let mut lines = startup_tests::ready();
                        lines[slot as usize] = None;
                        t.m.update(lines, true)?;
                    } else {
                        t.m.lines_end();
                    }
                    let (ends, gone, error) = told(t, start)?;
                    let proven = !matches!(call, Second | Dialed);
                    let failed = proven.then_some(Reason::Failed as u32);
                    assert_eq!(ends, Vec::from_iter(failed), "{case}");
                    assert_eq!(gone, card, "{case}");
                    let error = error.map(|e| e.rsplit('.').next().unwrap().to_owned());
                    let told = match call {
                        Held => Some("Retry"),
                        // Nobody says that this one was not dialed.
                        Dialed if card => Some("WrongState"),
                        _ => None,
                    };
                    assert_eq!(error.as_deref(), told, "{case}");
                    assert_eq!(t.dials(), 0, "{case}");
                    Ok(())
                })?;
            }
        }
    }
    Ok(())
}

/// From CreateCall, the way of the button in Calls. Model only: it shows what
/// this service does, not what a modem or a network answers.
#[test]
fn a_call_for_help_needs_no_network_of_its_own() -> Result<()> {
    for number in ["112", "110", "911"] {
        for alone in [false, true] {
            bench(|t, slot| {
                let other = Slot::ALL[1 - slot as usize];
                unserved(t, alone.then_some(other))?;
                heard(t, slot, Reach::Heard);
                let id = t.create_to(slot, number)?;
                let serial = t.call(id, "Start")?;
                assert_eq!(ops(t), [9], "{number}: at once, and only for help");
                assert!(t.reply(serial)?.is_none());
                for _ in 0..3 {
                    t.turn()?;
                }
                assert_eq!(ops(t), [0u8; 0], "once");
                // A second press is no second call.
                let _ = t.call(id, "Start")?;
                assert_eq!(ops(t), [0u8; 0]);
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[test]
fn without_a_cell_a_call_for_help_waits_and_then_asks_the_modem() -> Result<()> {
    for later_heard in [true, false] {
        bench(|t, slot| {
            unserved(t, None)?;
            heard(t, slot, Reach::Nothing);
            let id = t.create_to(slot, "112")?;
            let serial = t.call(id, "Start")?;
            for _ in 0..3 {
                t.turn()?;
                assert!(t.reply(serial)?.is_none());
                assert_eq!(t.state(id), State::Call(CallState::Draft, Reason::None));
            }
            assert_eq!(ops(t), [0u8; 0]);
            if later_heard {
                heard(t, slot, Reach::Heard);
            } else {
                t.m.outgoing.held.as_mut().unwrap().since_ns -= HEAR_NS;
            }
            t.turn()?;
            assert_eq!(ops(t), [9]);
            Ok(())
        })?;
    }
    // Hung up while it waited.
    bench(|t, slot| {
        unserved(t, None)?;
        let id = t.create_to(slot, "112")?;
        let serial = t.call(id, "Start")?;
        t.turn()?;
        let end = t.call(id, "Hangup")?;
        t.turn()?;
        assert!(t.reply(end)?.is_some() || t.reply(serial)?.is_some());
        heard(t, slot, Reach::Heard);
        t.turn()?;
        assert_eq!(ops(t), [0u8; 0]);
        Ok(())
    })
}

/// A network of either card is the better way, also when it comes meanwhile.
#[test]
fn a_call_for_help_prefers_a_line_with_a_network() -> Result<()> {
    bench(|t, slot| {
        // The other card has one: this line answers at once, and the dialer
        // asks the other one.
        let mut lines = startup_tests::ready();
        let line = lines[slot as usize].as_mut().unwrap();
        (line.status, line.registration) = (LineState::Searching, 2);
        t.m.update(lines, true)?;
        t.m.outgoing.served = [None, None];
        heard(t, slot, Reach::Heard);
        let mut number = dbus::arg::PropMap::new();
        number.insert(
            "number".into(),
            dbus::arg::Variant(Box::new("112".to_string())),
        );
        let request = Message::new_method_call(MM, modem(slot), VOICE, "CreateCall")?;
        let serial = t.send(request.append1(number))?;
        assert!(t.reply(serial)?.unwrap().is_err());
        assert_eq!(ops(t), [0u8; 0]);
        let other = Slot::ALL[1 - slot as usize];
        let id = t.create_to(other, "112")?;
        t.call(id, "Start")?;
        assert_eq!(ops(t), [1], "an ordinary dial, as before");
        Ok(())
    })?;
    bench(|t, slot| {
        unserved(t, None)?;
        heard(t, slot, Reach::Nothing);
        let id = t.create_to(slot, "112")?;
        t.call(id, "Start")?;
        t.turn()?;
        t.m.update(startup_tests::ready(), true)?;
        t.turn()?;
        assert_eq!(ops(t), [1]);
        Ok(())
    })
}

#[test]
fn only_a_number_for_help_goes_out_without_a_network() -> Result<()> {
    bench(|t, slot| {
        unserved(t, None)?;
        heard(t, slot, Reach::Heard);
        for to in ["0000001", "118", "999", "+112", "1120"] {
            let mut number = dbus::arg::PropMap::new();
            number.insert(
                "number".into(),
                dbus::arg::Variant(Box::new(to.to_string())),
            );
            let request = Message::new_method_call(MM, modem(slot), VOICE, "CreateCall")?;
            let serial = t.send(request.append1(number))?;
            assert!(t.reply(serial)?.unwrap().is_err(), "{to}");
        }
        assert_eq!(ops(t), [0u8; 0]);
        Ok(())
    })
}

/// The rest of the call on a line which still has no network: the answer of
/// the modem, the ringing, the conversation and its end, or a refusal.
#[test]
fn a_call_for_help_is_followed_to_its_end_without_a_network() -> Result<()> {
    for refused in [false, true] {
        bench(|t, slot| {
            unserved(t, None)?;
            heard(t, slot, Reach::Heard);
            let id = t.create_to(slot, "112")?;
            t.call(id, "Start")?;
            assert_eq!(ops(t), [9]);
            let owner = t.m.backend.line(slot).owner;
            let mut sequence = 0;
            let see = |t: &mut Bench<'_>, event: Voice<'_>| {
                let now = crate::engine::boottime().unwrap();
                let voice = &mut t.m.work.voice;
                let update = voice.observe(&mut t.m.backend, owner, now, event).unwrap();
                t.m.work.voice_update(update).unwrap();
            };
            let (_, ticket) = t.m.work.call_attempt().unwrap();
            let outcome = crate::voice_fixture::Outcome::Confirmed;
            see(t, Voice::Cs(cs::Event::Receipt { ticket, outcome }));
            let mut frame = |t: &mut Bench<'_>, bytes: &[u8]| {
                sequence += 1;
                let frame = cs::wire::Frame::new(sequence, bytes).unwrap();
                see(t, Voice::Cs(cs::Event::Frame(frame)));
            };
            if refused {
                frame(t, &[0x80, 1, 2, 2, 1, 1, 0x01, 0x80]);
                t.turn()?;
                assert!(matches!(t.state(id), State::Call(CallState::Ended, _)));
                return Ok(());
            }
            frame(t, &[0x80, 1, 2, 2, 1, 1, 0x00, 0x80]);
            for (code, phase) in [
                (3, CallState::Dialing),
                (4, CallState::Alerting),
                (1, CallState::Active),
            ] {
                let mut list = vec![2, 6, 2, 1, 0, 0, 1, 1, code, 0, 3, 0x21];
                list.extend_from_slice(b"112");
                frame(t, &list);
                t.turn()?;
                assert!(
                    matches!(t.state(id), State::Call(p, _) if p == phase),
                    "{code}"
                );
            }
            // The user ends it.
            t.call(id, "Hangup")?;
            assert_eq!(ops(t), [3]);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn a_dial_that_was_handed_over_is_not_a_draft_any_more() -> Result<()> {
    for lost in [false, true] {
        bench(|t, slot| {
            let id = t.create(slot)?;
            t.turn()?;
            let serial = t.call(id, "Start")?;
            assert_eq!(t.dials(), 1);
            if lost {
                // The driver answers that it does not know what happened.
                let (attempt, ticket) = t.m.work.call_attempt().unwrap();
                t.m.work
                    .voice
                    .observe(
                        &mut t.m.backend,
                        attempt.owner,
                        crate::engine::boottime().unwrap(),
                        Voice::Cs(cs::Event::Receipt {
                            ticket,
                            outcome: crate::voice_fixture::Outcome::Unknown,
                        }),
                    )
                    .map(drop)
                    .unwrap();
            }
            assert!(t.m.work.untouched_draft(&t.m.backend).is_none());
            let before = t.state(id);
            for _ in 0..3 {
                t.turn()?;
            }
            let owner = t.m.backend.line(slot).owner;
            assert!(t
                .m
                .work
                .refuse_untouched(&mut t.m.backend, owner, id)
                .is_err());
            assert_eq!(t.state(id), before);
            assert_ne!(t.state(id), FAILED);
            assert_eq!(t.dials(), 0);
            if !lost {
                assert!(t.reply(serial)?.is_none());
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// The button of a headset: the last number on the card it was dialed with,
/// once, and never another number or another card instead.
#[test]
fn a_redial_is_the_last_call_on_its_own_card_or_nothing() -> Result<()> {
    let redial = |t: &mut Bench<'_>| {
        let request = Message::new_method_call(MM, ROOT, AUDIO, "Redial")?;
        let serial = t.send(request)?;
        t.reply(serial)
    };
    let refused = |t: &mut Bench<'_>, code: &str| -> Result<()> {
        let name = redial(t)?.unwrap().err().unwrap();
        assert!(name.ends_with(code), "{name} is not {code}");
        assert_eq!(t.dials(), 0);
        Ok(())
    };
    bench(|t, slot| {
        refused(t, "NotFound")?;
        let id = t.create_to(slot, "0000007")?;
        t.turn()?;
        // A draft was never dialed.
        refused(t, "NotFound")?;
        let _ = t.call(id, "Start")?;
        assert_eq!(t.dials(), 1);
        let owner = t.m.backend.line(slot).owner;
        t.m.outgoing_step(owner, id, CallState::Dialing, Reason::Started);
        // The conversation is not over: a second press changes nothing.
        refused(t, "WrongState")?;
        assert_eq!(t.m.outgoing.last.as_ref().unwrap().0, owner);
        Ok(())
    })?;
    bench(|t, slot| {
        let owner = t.m.backend.line(slot).owner;
        t.m.outgoing.last = Some((owner, "0000007".into()));
        let answer = redial(t)?.unwrap()?;
        let path = answer.read1::<ObjectPath>()?.into_static();
        let (line, id) = t.m.work.untouched_draft(&t.m.backend).unwrap();
        assert_eq!(
            (line, &*path),
            (owner, &*super::super::publish::call_path(id))
        );
        assert_eq!(t.m.backend.object(id).unwrap().number, "0000007");
        // Nothing is dialed before the client starts its own call, and the
        // repeated button does not make a second one.
        assert_eq!(t.dials(), 0);
        refused(t, "WrongState")?;
        let _ = t.call(id, "Start")?;
        assert_eq!(t.dials(), 1);
        Ok(())
    })?;
    bench(|t, slot| {
        // The card was changed after the call.
        let mut old = t.m.backend.line(slot).owner;
        old.generation += 1;
        t.m.outgoing.last = Some((old, "0000007".into()));
        refused(t, "NotFound")
    })
}

#[test]
fn only_a_passing_refusal_waits_and_not_beyond_its_time() {
    for code in ["InProgress", "Timeout", "WrongState"] {
        assert_eq!(verdict(code, 9, 10), Verdict::Wait);
        assert_eq!(verdict(code, 10, 10), Verdict::Refuse);
    }
    for code in ["InvalidArgs", "Unsupported", "Unauthorized", "Aborted", ""] {
        assert_eq!(verdict(code, 0, 10), Verdict::Refuse);
    }
}

/// One card changes from LTE to 2G in this moment, or it was unlocked just
/// now. Its network is the better way, and only after its time the modem is
/// asked for a cell of anybody.
#[test]
fn a_call_for_help_gives_a_change_of_networks_its_time() -> Result<()> {
    for (served, comes) in [(true, true), (true, false), (false, true), (false, false)] {
        bench(|t, slot| {
            let other = Slot::ALL[1 - slot as usize];
            t.turn()?;
            let kept = t.m.outgoing.served;
            unserved(t, Some(other))?;
            if served {
                t.m.outgoing.served = kept;
            }
            t.m.outgoing.unserved = [None, None];
            t.turn()?;
            heard(t, slot, Reach::Heard);
            let id = t.create_to(slot, "112")?;
            let serial = t.call(id, "Start")?;
            for _ in 0..3 {
                t.turn()?;
                assert!(t.reply(serial)?.is_none());
            }
            assert_eq!(ops(t), [0u8; 0], "a cell is heard, and it still waits");
            if comes {
                let mut lines = startup_tests::ready();
                lines[other as usize] = None;
                t.m.update(lines, true)?;
            } else {
                let past = |at: &mut Option<(Binding, u64)>| {
                    if let Some((_, at)) = at {
                        *at = at.saturating_sub(CHANGE_NS);
                    }
                };
                t.m.outgoing.served.iter_mut().for_each(past);
                t.m.outgoing.unserved.iter_mut().for_each(past);
            }
            t.turn()?;
            assert_eq!(ops(t), [if comes { 1 } else { 9 }]);
            Ok(())
        })?;
    }
    Ok(())
}

#[path = "help_line_tests.rs"]
mod help_line;
