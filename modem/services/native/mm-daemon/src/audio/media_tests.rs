//! Use the same synthetic backend as the D18 voice tests. Only completion
//! receipts are simulated. No MM transport, helper process or bus is opened.
use crate::voice_fixture as support;

use super::{check_signal, roster};
#[cfg(all(feature = "service", not(feature = "guest")))]
use crate::audio_fixture::dir;
use a22x_audio_core::{Bearer, Command, Event, Helper, Phase, Session, Signal, State};
use support::{
    ims::client::{Fallback, Fault},
    ticket, token, Binding, CallEvent, Error, Outcome, Rig, E, N, ONE, R, TWO,
};

fn apply(r: &Rig, state: &mut State, phase: Option<Phase>, ring: bool) -> Option<Session> {
    let rows = roster(&r.b, &r.s, true).unwrap();
    assert_eq!(rows, r.s.audio_roster(&r.b).unwrap());
    assert_eq!(rows.owner, phase.map(|_| r.owner));
    assert_eq!(rows.calls().list.first().map(|c| c.phase), phase);
    let mut u = rows.apply(state, r.owner, r.now).unwrap();
    let mut ringing = None;
    for _ in 0..8 {
        assert!(u.fault.is_none() && u.reply.is_none());
        let Some(effect) = u.effect else {
            assert_eq!(ringing, Some(ring));
            assert_eq!(state.session(Helper::Inhibit).is_some(), phase.is_some());
            assert_eq!(state.quiescent(), phase.is_none());
            return state.session(Helper::Voice);
        };
        assert_eq!(effect.ticket.binding(), r.owner);
        match effect.command {
            Command::Ringback(on) => assert!(ringing.replace(on).is_none()),
            Command::Dtmf { .. } => panic!("unsolicited tone"),
            _ => {}
        }
        u = state
            .observe(
                r.owner,
                r.now,
                Event::Completed {
                    ticket: effect.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
    }
    panic!("media transaction failed to settle")
}

fn single(owner: Binding) -> (Rig, State) {
    let mut r = Rig::new(owner, false);
    r.epoch = Some(79);
    r.online();
    r.s.refresh_worker(owner, 79, false, true, true).unwrap();
    (r, State::new(owner))
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn audio_sync_cancels_the_gap_on_worker_loss_even_before_transport_is_available() {
    use super::super::{Attempt, AudioIo, Controller};
    use a22x_audio_core::{Request, GAP_NS, ON_NS};

    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        let id = r.active();
        let rows = roster(&r.b, &r.s, true).unwrap();
        assert!(apply(&r, &mut state, Some(Phase::Active), false).is_some());
        let first = state
            .prepare(
                owner,
                1,
                10,
                Request::SendDtmf {
                    call: id,
                    tones: "12",
                },
            )
            .unwrap()
            .effect
            .unwrap();
        let _ = state
            .observe(
                owner,
                10,
                Event::Completed {
                    ticket: first.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
        let _ = state.observe(owner, 10 + ON_NS, Event::Tick).unwrap();
        let due = 10 + ON_NS + GAP_NS;
        assert_eq!(state.deadline_ns(), Some(due));

        // Only descriptor validation. No transport exists and neither helper
        // can run. The public Active object outlives the synthetic worker.
        let tmp = dir::Temp::new();
        tmp.program(b"\x7fELF");
        let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
        audio.state[owner.slot as usize] = Some((owner, state));
        audio.focus = Some(Attempt::fixture(8, owner, 1, 0));
        audio.last = rows;
        let mut work = crate::engine::Work::new(None);
        work.voice = r.s;
        work.audio = Some(audio);
        assert_eq!(work.voice.active(&r.b), Some((owner, id)));
        assert_eq!(work.audio_sync(&r.b), Err(Error::Protocol));
        let state = work.audio.as_mut().unwrap().current(owner).unwrap();
        assert_eq!(state.deadline_ns(), None);
        assert!(state
            .observe(owner, due, Event::Tick)
            .unwrap()
            .effect
            .is_none());
    }
}

#[test]
fn selected_single_ims_keypad_needs_the_active_object_on_the_same_sim() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        let (mut r, mut state) = single(owner);
        let (id, dial) = r.dial();
        let rows = roster(&r.b, &r.s, true).unwrap();
        let digit = Signal::Ims { event: 11 };
        assert_eq!(
            check_signal(rows, owner, id, digit, true),
            Err(Error::WrongState)
        );
        let _ = r.out(dial, CallEvent::Active);
        let rows = roster(&r.b, &r.s, true).unwrap();
        assert!(apply(&r, &mut state, Some(Phase::Active), false).is_some());
        let intent = r
            .req(support::Request::SendDtmf {
                call: id,
                tones: "#d",
            })
            .unwrap()
            .intent
            .unwrap();
        let effect =
            r.s.send_tone(&r.b, &mut state, r.now, intent)
                .unwrap()
                .effect
                .unwrap();
        assert!(
            matches!(effect.command, Command::Dtmf { call, signal } if call == id && signal == digit)
        );
        assert_eq!(check_signal(rows, owner, id, digit, true), Ok(()));
        assert_eq!(check_signal(rows, peer, id, digit, true), Err(Error::Stale));
        assert_eq!(
            check_signal(rows, owner, id, digit, false),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check_signal(rows, owner, id, Signal::CsStart { ascii: b'1' }, true),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check_signal(rows, owner, id, Signal::Ims { event: 16 }, true),
            Err(Error::InvalidArgs)
        );
        let bye = token(r.req(R::Hangup(id)).unwrap());
        let during_close = roster(&r.b, &r.s, true).unwrap();
        assert_eq!(
            check_signal(during_close, owner, id, digit, true),
            Err(Error::InProgress)
        );
        let _ = r.write(bye);
        let gone = roster(&r.b, &r.s, true).unwrap();
        assert_eq!(
            check_signal(gone, owner, id, digit, true),
            Err(Error::Stale)
        );
    }
}

#[test]
fn outgoing_ims_starts_on_write_and_keeps_one_lease_through_alert_and_answer() {
    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        let id = r.draft();
        assert_eq!(apply(&r, &mut state, Some(Phase::Draft), false), None);
        let t = token(r.req(R::Start(id)).unwrap());
        assert_eq!(roster(&r.b, &r.s, false), Err(Error::Unsupported));
        let _ = r.start(t);
        assert_eq!(apply(&r, &mut state, Some(Phase::Draft), false), None);
        let _ = r.finish(t, Outcome::Confirmed);
        let voice = apply(&r, &mut state, Some(Phase::Dialing), false).unwrap();
        let _ = r.out(t.serial, CallEvent::Ringing);
        assert_eq!(
            apply(&r, &mut state, Some(Phase::RingingOut), true),
            Some(voice)
        );
        let _ = r.out(t.serial, CallEvent::Active);
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );
        let _ = r
            .worker(
                Some(id),
                N::Voice(E::Outgoing {
                    dial: t.serial,
                    event: CallEvent::Ended("remote".into()),
                }),
                Some(t.serial),
            )
            .unwrap();
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[test]
fn media_start_keeps_pickup_ringing_and_reuses_only_its_worker_lease() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let (mut r, mut state) = single(owner);
        let id = r.incoming();
        assert!(!r.s.prepare_receive(&r.b, owner, 79, r.now));
        let answer = token(r.req(R::Answer(id)).unwrap());
        assert!(!r.s.prepare_receive(&r.b, owner, 79, r.now));
        let _ = r.start(answer);
        assert!(!r.s.prepare_receive(&r.b, owner, 79, r.now));
        let _ = r.finish(answer, Outcome::Confirmed);
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        assert!(!r.s.prepare_receive(&r.b, owner, 80, r.now));
        assert!(!r.s.prepare_receive(&r.b, other, 79, r.now));
        assert!(!r.s.prepare_receive(&r.b, owner, 79, answer.deadline_ns));
        assert!(!r.s.prepare_receive(
            &r.b,
            Binding {
                generation: owner.generation + 1,
                ..owner
            },
            79,
            r.now
        ));
        assert!(r.s.prepare_receive(&r.b, owner, 79, r.now));
        assert!(!r.s.prepare_receive(&r.b, owner, 79, r.now));
        let staged = apply(&r, &mut state, Some(Phase::RingingIn), false).unwrap();
        assert!(!state.local_audio_ready());
        assert_eq!(state.should_probe(r.now, true), None);
        assert_eq!(r.b.unresolved().unwrap().object(), id);
        assert_eq!(
            apply(&r, &mut state, Some(Phase::RingingIn), false),
            Some(staged)
        );
        assert!(r
            .worker(None, N::Voice(E::Active), Some(answer.serial))
            .is_err());
        assert_eq!(
            apply(&r, &mut state, Some(Phase::RingingIn), false),
            Some(staged)
        );
        assert!(!state.local_audio_ready());
        let _ = r
            .worker(Some(id), N::Voice(E::Active), Some(answer.serial))
            .unwrap();
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(staged)
        );
        assert!(state.local_audio_ready());
        assert!(r.b.unresolved().is_none());
        assert!(!r.s.prepare_receive(&r.b, owner, 79, r.now));
        let bye = token(r.req(R::Hangup(id)).unwrap());
        let _ = r.write(bye);
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[test]
fn incoming_ims_waits_for_active_and_releases_on_confirmed_hangup() {
    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        let id = r.incoming();
        assert_eq!(roster(&r.b, &r.s, false), Err(Error::Unsupported));
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        let answer = token(r.req(R::Answer(id)).unwrap());
        let _ = r.write(answer);
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        assert_eq!(
            r.worker(None, N::Voice(E::Active), Some(answer.serial))
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        let _ = r
            .worker(Some(id), N::Voice(E::Active), Some(answer.serial))
            .unwrap();
        let voice = apply(&r, &mut state, Some(Phase::Active), false).unwrap();
        let bye = token(r.req(R::Hangup(id)).unwrap());
        let _ = r.start(bye);
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );
        let _ = r.finish(bye, Outcome::Confirmed);
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[test]
fn failed_dial_has_no_voice_and_uncertainty_never_redials() {
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Rejected, Outcome::Unknown] {
            let (mut r, mut state) = single(owner);
            let id = r.draft();
            let t = token(r.req(R::Start(id)).unwrap());
            let _ = r.start(t);
            let _ = r.finish(t, outcome);
            let phase = (outcome == Outcome::Unknown).then_some(Phase::Draft);
            assert_eq!(apply(&r, &mut state, phase, false), None);
            if outcome == Outcome::Unknown {
                assert_eq!(r.s.uncertain(), Some(t));
                assert!(r.req(R::Start(id)).is_err());
            }
        }
    }
}

#[test]
fn fallback_stops_ims_before_any_independent_cs_decision() {
    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        let (id, dial) = r.dial();
        assert!(apply(&r, &mut state, Some(Phase::Dialing), false).is_some());
        let u = r.out(dial, CallEvent::Fallback(Fallback::NotRegistered));
        assert_eq!(u.candidate.unwrap().id, id);
        let rows = roster(&r.b, &r.s, true).unwrap();
        assert_eq!(rows.calls().volte_path, None);
        assert_eq!(apply(&r, &mut state, Some(Phase::Dialing), false), None);
        assert_eq!(r.s.current_calls(&r.b, owner).unwrap().cs_live().count(), 0);
    }
}

#[test]
fn worker_loss_releases_only_the_matching_generation() {
    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        let _ = r.active();
        let voice = apply(&r, &mut state, Some(Phase::Active), false).unwrap();
        let loss = || N::Withdraw(E::Fault(Fault::WorkerCrash));
        r.epoch = Some(78);
        assert_eq!(r.notice(loss(), None).err(), Some(Error::Stale));
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );
        r.epoch = Some(79);
        let _ = r.notice(loss(), None).unwrap();
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[test]
fn incoming_cs_even_with_registered_ims_requires_its_own_active_frame() {
    for owner in [ONE, TWO] {
        let (mut r, mut state) = single(owner);
        r.s.refresh_worker(owner, 79, true, true, true).unwrap();
        let _ = r.frame(1, &[2, 2, 3]).unwrap();
        let id = r.s.list(&r.b, owner).unwrap()[0];
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        assert!(!r.s.owns_ims());
        let t = ticket(r.req(R::Answer(id)).unwrap());
        let _ = r.cs_write(t);
        assert_eq!(apply(&r, &mut state, Some(Phase::RingingIn), false), None);
        let _ = r.frame(2, &[2, 5, 3, 0, 0, 1, 3]).unwrap();
        assert!(apply(&r, &mut state, Some(Phase::Active), false).is_some());
        let _ = r.frame(3, &[2, 5, 3, 0, 0, 1, 4]).unwrap();
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[test]
fn cs_dialing_stays_silent_and_grouped_ims_needs_the_selected_runtime() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let mut state = State::new(owner);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(t);
        assert_eq!(roster(&r.b, &r.s, false), roster(&r.b, &r.s, true));
        assert_eq!(apply(&r, &mut state, Some(Phase::Dialing), false), None);
        let _ = r.frame(1, &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0]).unwrap();
        assert_eq!(
            roster(&r.b, &r.s, true).unwrap().calls().list[0].bearer,
            Bearer::Cs
        );
        assert!(apply(&r, &mut state, Some(Phase::Active), false).is_some());

        let mut r = Rig::new(owner, true);
        let _ = r.group();
        assert_eq!(roster(&r.b, &r.s, false), Err(Error::Unsupported));
        assert_eq!(roster(&r.b, &r.s, true), r.s.audio_roster(&r.b));
    }
}

/// Calls right after one on the other SIM: the first packet comes after the
/// ACK. Then the worker reports the call as active and at once as the first
/// leg of a group, and the mixer sees both in one list.
#[test]
fn the_prepared_voice_fits_its_call_as_the_first_leg_of_a_group() {
    use support::{ims::client::LegState, A};
    for owner in [ONE, TWO] {
        for one_turn in [false, true] {
            let mut r = Rig::new(owner, true);
            r.epoch = Some(79);
            r.online();
            r.s.refresh_worker(owner, 79, false, true, true).unwrap();
            let mut state = State::new(owner);
            let id = r.incoming();
            let answer = token(r.req(R::Answer(id)).unwrap());
            let _ = r.start(answer);
            let _ = r.finish(answer, Outcome::Confirmed);
            assert!(r.s.prepare_receive(&r.b, owner, 79, r.now));
            let staged = apply(&r, &mut state, Some(Phase::RingingIn), false).unwrap();
            let active = N::Voice(E::Active);
            let _ = r.worker(Some(id), active, Some(answer.serial)).unwrap();
            if !one_turn {
                let voice = apply(&r, &mut state, Some(Phase::Active), false);
                assert_eq!(voice, Some(staged));
            }
            let _ = r.leg(A, LegState::Active, None);
            let rows = roster(&r.b, &r.s, true).unwrap();
            assert_eq!(rows.calls().list[0].bearer, Bearer::MultiIms);
            assert_eq!(
                apply(&r, &mut state, Some(Phase::Active), false),
                Some(staged),
                "the same helper, not a second one"
            );
            assert!(state.talking(id) && state.local_audio_ready());
            assert_eq!((state.revivals(), state.deadline_ns()), (0, None));
        }
    }
}

/// One line, two calls: the speech helper is started once, stays through the
/// hold, the answer, the swap and the end of either call, and goes last.
#[test]
fn a_group_keeps_one_voice_lease_until_its_last_call_ends() {
    use support::{ims::client::LegState, A, B};
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let mut state = State::new(owner);
        let first = r.group();
        let voice = apply(&r, &mut state, Some(Phase::Active), false).unwrap();
        let digit = Signal::Ims { event: 1 };
        let keypad =
            |r: &Rig, id| check_signal(roster(&r.b, &r.s, true).unwrap(), owner, id, digit, true);
        assert_eq!(keypad(&r, first), Ok(()));
        let second = r.waiting();
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );

        let answer = token(r.req(R::Answer(second)).unwrap());
        let _ = r.write(answer);
        assert_eq!(keypad(&r, first), Err(Error::InProgress));
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );
        let _ = r.leg(A, LegState::Held, None);
        assert_eq!(apply(&r, &mut state, Some(Phase::Held), false), Some(voice));
        let _ = r.leg(B, LegState::Active, None);
        assert_eq!(apply(&r, &mut state, Some(Phase::Held), false), Some(voice));
        assert_eq!(keypad(&r, first), Err(Error::WrongState));
        assert_eq!(keypad(&r, second), Ok(()));

        // The held party of the second call: only the microphone follows.
        let u = r.leg(B, LegState::Active, Some("held-by-peer"));
        assert!(u.audio_changed && r.s.held_by_peer(&r.b, second));
        assert_eq!(apply(&r, &mut state, Some(Phase::Held), false), Some(voice));
        assert!(state.control().unwrap().mute && !state.properties().mute);
        let _ = r.leg(B, LegState::Ended, Some("remote"));
        assert_eq!(apply(&r, &mut state, Some(Phase::Held), false), Some(voice));
        assert!(state.control().is_none());
        let _ = r.leg(A, LegState::Active, None);
        assert_eq!(
            apply(&r, &mut state, Some(Phase::Active), false),
            Some(voice)
        );
        let _ = r.leg(A, LegState::Ended, Some("remote"));
        let _ = r.send(E::MultiDone);
        assert_eq!(apply(&r, &mut state, None, false), None);
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
mod focus {
    use super::super::super::{AudioIo, Controller, Transport};
    use super::*;
    use a22x_audio_core::Request;
    use a22x_audio_io::{CONTROL, STATUS, TONE};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    // Same standalone fixture as the audio-io tests. Its two roles only
    // communicate through files in this private directory.
    pub(super) fn synthetic() -> dir::Temp {
        use std::sync::OnceLock;
        static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
        let tmp = dir::Temp::new();
        tmp.program(IMAGE.get_or_init(|| {
            let path = tmp.0.join("helper");
            let ok = std::process::Command::new("rustc")
                .args([
                    "--edition=2021",
                    "-Cstrip=symbols",
                    "../../audio-io/tests/support/mock.rs",
                    "-o",
                ])
                .arg(&path)
                .env_remove("LD_LIBRARY_PATH")
                .env("TMPDIR", &tmp.0)
                .status()
                .unwrap();
            assert!(ok.success());
            fs::read(&path).unwrap()
        }));
        tmp
    }

    pub(super) fn wait(mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(8);
        while !done() {
            assert!(Instant::now() < until, "synthetic audio receipt");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[derive(PartialEq)]
    enum Terminal {
        BlockedDuringCall,
        BlockedAtStop,
        BlockedAtShutdown,
        RevertedDuringCall,
        RevertedAtStop,
        NoReceipt,
    }

    fn incoming(owner: Binding, mode: Terminal) {
        let tmp = synthetic();
        let status = tmp.0.join(STATUS);
        if mode == Terminal::RevertedAtStop {
            fs::write(tmp.0.join("voice.mode"), "revert 105").unwrap();
        }
        // Here even a new helper cannot tell where the voice is.
        fs::write(tmp.0.join("cannot-clean"), "").unwrap();
        let (mut t, journal) = Transport::interface_fixture(owner);
        let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
        let (mut r, _) = single(owner);
        let mut serial = 0;
        let id = r.incoming();
        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
        let initial = audio.focus.unwrap();
        assert_eq!(initial.owner, owner);
        let path = journal.join(format!("pending.{:016x}", initial.tag));
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[..6], b"MMIO02");
        assert_eq!(raw[7], 0);
        assert_eq!(raw[8], initial.op as u8);
        assert_eq!(t.writes(), (true, 1, 0));
        wait(|| tmp.0.join("wake.ready").exists());
        let answer = token(r.req(R::Answer(id)).unwrap());
        let _ = r.write(answer);
        let _ = r
            .worker(Some(id), N::Voice(E::Active), Some(answer.serial))
            .unwrap();
        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
        wait(|| tmp.0.join("voice.ready").exists());
        assert_eq!(
            audio.request(
                &mut t,
                3,
                Some(owner),
                Request::SetBluetooth {
                    on: true,
                    monotonic_ns: 105,
                }
            ),
            Ok(true)
        );
        fs::write(&status, "105 active\n").unwrap();
        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
        assert!(audio.properties().bluetooth_active);
        if matches!(
            mode,
            Terminal::BlockedDuringCall | Terminal::RevertedDuringCall
        ) {
            fs::write(&status, "105 blocked\n").unwrap();
            wait(|| {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                !audio.stopping && audio.io.pending_release().is_some()
            });
            assert!(audio.properties().bluetooth_blocked);
            if mode == Terminal::RevertedDuringCall {
                fs::write(&status, "105 reverted\n").unwrap();
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                assert!(audio.io.pending_release().is_none());
                assert!(audio.focus == Some(initial));
                assert_eq!(fs::read(&path).unwrap(), raw);
                assert!(t.journal_idle().is_err());
            }
        }
        let bye = token(r.req(R::Hangup(id)).unwrap());
        let _ = r.start(bye);
        let _ = r.finish(bye, Outcome::Confirmed);
        if matches!(mode, Terminal::BlockedAtStop | Terminal::BlockedAtShutdown) {
            fs::write(&status, "105 blocked\n").unwrap();
        }
        if mode == Terminal::NoReceipt {
            fs::remove_file(&status).unwrap();
        }
        wait(|| {
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            !audio.stopping
                && audio.io.session(Helper::Voice).is_none()
                && audio.io.session(Helper::Inhibit).is_none()
        });
        assert!(!tmp.0.join(CONTROL).exists() && !tmp.0.join(TONE).exists());
        let publish = || {
            // Model atomic publication by the original helper. Never remove
            // the journal in the test: settlement belongs to the controller.
            let temp = tmp.0.join("final");
            fs::write(&temp, "105 reverted\n").unwrap();
            fs::rename(&temp, &status).unwrap();
        };
        if mode == Terminal::BlockedAtShutdown {
            let mut work = crate::engine::Work::new(Some(t));
            work.voice = r.s;
            work.audio = Some(audio);
            for _ in 0..2 {
                assert!(!work.profile_resting(&r.b));
                assert_eq!(crate::audio::shutdown(&mut work), Ok(false));
                assert_eq!(fs::read(&path).unwrap(), raw);
                assert!(work.io().unwrap().journal_idle().is_err());
                assert_eq!(work.io().unwrap().writes(), (true, 1, 0));
            }
            publish();
            wait(|| crate::audio::shutdown(&mut work).unwrap());
            assert!(work.profile_resting(&r.b));
            assert!(!path.exists());
            work.io().unwrap().journal_idle().unwrap();
            assert_eq!(work.io().unwrap().writes(), (false, 1, 0));
            fs::remove_dir(&journal).unwrap();
            return;
        }
        if !matches!(
            mode,
            Terminal::RevertedAtStop | Terminal::RevertedDuringCall
        ) {
            assert!(audio.io.pending_release().is_some());
            assert!(audio.get().is_some_and(State::quiescent));
            for invalid in [
                None,
                Some("105 blocked"),
                Some("105 active"),
                Some("106 reverted"),
                Some("105  reverted"),
                Some("0105 reverted"),
                Some("105 reverted\nextra"),
            ] {
                if let Some(text) = invalid {
                    fs::write(&status, text).unwrap();
                }
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                assert!(audio.focus == Some(initial));
                assert!(audio.properties().bluetooth_blocked);
                assert!(!audio.idle() && !audio.local());
                assert!(audio.blocked(ONE) && audio.blocked(TWO));
                assert!(t.journal_idle().is_err());
                assert_eq!(t.writes(), (true, 1, 0));
                assert_eq!(fs::read(&path).unwrap(), raw);
            }
            publish();
        }
        wait(|| {
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            audio.focus.is_none()
        });
        for _ in 0..2 {
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            assert!(audio.focus.is_none());
            assert!(audio.io.pending_release().is_none());
            assert!(audio.idle() && audio.local());
            assert!(!audio.properties().bluetooth_blocked);
            assert!(!path.exists());
            t.journal_idle().unwrap();
            assert_eq!(t.writes(), (false, 1, 0));
        }
        fs::remove_dir(&journal).unwrap();
    }

    /// Two headsets of the same name. The voice moves only after the first
    /// one has given it back, and to exactly the chosen address.
    #[test]
    fn a_person_moves_the_voice_to_the_other_headset() {
        use a22x_audio_core::{Address, Headset};
        let headset = |n| Headset {
            address: Address([0xaa, 0, 0, 0, 0, n]),
            name: "Buds".into(),
            watch: false,
        };
        let (one, two) = (headset(1), headset(2));
        for owner in [ONE, TWO] {
            let tmp = synthetic();
            let (mut t, journal) = Transport::interface_fixture(owner);
            let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
            audio.auto = false;
            let (mut r, _) = single(owner);
            let mut serial = 0;
            let id = r.active();
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            wait(|| tmp.0.join("voice.ready").exists());
            assert!(audio.talking(id), "the microphone reaches the modem");
            // The three witnesses of an HD call: codec, packets, microphone.
            use a22x_voice_service::ims::client::MediaFlow;
            let wide = N::Publish(E::Media(MediaFlow::Running(Some(16000))));
            r.notice(wide, None).map(drop).unwrap();
            assert!(!r.s.hd(&r.b, id, audio.talking(id)));
            r.s.receiving(owner, true);
            assert!(r.s.hd(&r.b, id, audio.talking(id)));
            let file = || fs::read_to_string(tmp.0.join(CONTROL)).unwrap_or_default();
            let token = || {
                let text = file();
                let row = text.lines().find_map(|l| l.strip_prefix("bt="));
                row.map(str::to_owned)
            };
            // Nothing is connected yet.
            assert_eq!(audio.select_headset(&mut t, 10, two.address, 1), Ok(false));
            audio.roster.list = vec![one.clone(), two.clone()];
            assert!(audio.headsets().all(|(_, target)| !target), "no guess");
            let clock = || super::super::super::clock().unwrap().monotonic_ns;
            assert_eq!(
                audio.select_headset(&mut t, 11, two.address, clock()),
                Ok(true)
            );
            let first = token().unwrap();
            assert!(file().contains(&format!("headset={}\n", two.address)));
            fs::write(tmp.0.join(STATUS), format!("{first} active\n")).unwrap();
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            assert!(audio.properties().bluetooth_active);
            // The same choice again leaves the voice alone.
            assert_eq!(
                audio.select_headset(&mut t, 12, two.address, clock()),
                Ok(true)
            );
            assert_eq!(token(), Some(first.clone()));

            assert_eq!(
                audio.select_headset(&mut t, 13, one.address, clock()),
                Ok(true)
            );
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            assert_eq!(token(), None, "first the way back");
            assert!(!file().contains("headset="));
            fs::write(tmp.0.join(STATUS), format!("{first} reverted\n")).unwrap();
            wait(|| {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                token().is_some()
            });
            assert_ne!(token(), Some(first));
            assert!(file().contains(&format!("headset={}\n", one.address)));
            let picked: Vec<_> = audio.headsets().map(|(_, target)| target).collect();
            assert_eq!(picked, [true, false]);

            // The chosen one leaves: the other is no longer refused.
            audio.roster.list = vec![two.clone()];
            let on = |on| Request::SetBluetooth {
                on,
                monotonic_ns: clock(),
            };
            let second = token().unwrap();
            fs::write(tmp.0.join(STATUS), format!("{second} reverted\n")).unwrap();
            wait(|| {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                !audio.properties().bluetooth_requested
            });
            assert_eq!(audio.request(&mut t, 14, Some(owner), on(true)), Ok(true));
            assert!(token().is_some() && !file().contains("headset="));
            drop(audio);
            drop(t);
            let _ = fs::remove_dir_all(&journal);
        }
    }

    /// The state of the phone on 22.12.2026: an answered incoming call ends
    /// by the network, a new draft follows on the same SIM. The draft holds
    /// the audio lease, and with it the journal, the data and the voice.
    #[test]
    fn a_new_draft_after_a_network_end_is_not_blocked_by_its_own_lease() {
        // The emergency number has no IMS route here, so it needs this path.
        // A model only: this transport cannot write a dial.
        for (owner, peer, number) in [
            (ONE, TWO, "0000001"),
            (TWO, ONE, "0000001"),
            (ONE, TWO, "112"),
            (TWO, ONE, "112"),
        ] {
            let tmp = synthetic();
            let (mut t, journal) = Transport::interface_fixture(owner);
            let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
            let (mut r, _) = single(owner);
            let mut serial = 0;
            let first = r.incoming();
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            let answer = token(r.req(R::Answer(first)).unwrap());
            let _ = r.write(answer);
            let active = N::Voice(E::Active);
            let _ = r.worker(Some(first), active, Some(answer.serial)).unwrap();
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            wait(|| tmp.0.join("voice.ready").exists());
            let gone = N::Voice(E::Ended("remote".into()));
            let _ = r.worker(Some(first), gone, None).unwrap();
            wait(|| {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                audio.focus.is_none()
            });
            t.journal_idle().unwrap();
            // Nothing of that call is left which could refuse the next one.
            assert!(!r.s.owns_ims() && r.s.ims_start_ready(owner).unwrap());

            let id = r.req(R::Create(number)).unwrap().created.unwrap();
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            let lease = audio.focus.unwrap();
            let path = journal.join(format!("pending.{:016x}", lease.tag));
            let raw = fs::read(&path).unwrap();
            assert_eq!((raw[6], raw[8]), (owner.slot.number(), 30));

            let mut b = r.b;
            let mut work = crate::engine::Work::new(Some(t));
            work.voice = r.s;
            work.audio = Some(audio);
            assert!(!work.no_foreground_call(&b) && !work.profile_resting(&b));
            // The guard of the first circuit dial met the lease of the very
            // draft it was dialing, so such a dial could never go out.
            assert_eq!(
                work.io().unwrap().journal_idle(),
                Err(a22x_telephony::Error::InProgress)
            );
            work.circuit_journal(owner).unwrap();
            assert!(work.circuit_journal(peer).is_err());
            let open = work.io().unwrap().reserve(owner, 9_000, 0).unwrap();
            assert!(work.circuit_journal(owner).is_err());
            work.io().unwrap().settle(open).unwrap();
            work.circuit_journal(owner).unwrap();

            // Ending the untouched draft gives everything back.
            assert_eq!(work.untouched_draft(&b), Some((owner, id)));
            work.refuse_untouched(&mut b, owner, id).unwrap();
            wait(|| {
                work.audio_sync(&b).unwrap();
                !path.exists()
            });
            work.io().unwrap().journal_idle().unwrap();
            assert!(work.no_foreground_call(&b) && work.profile_resting(&b));
            fs::remove_dir(&journal).unwrap();
        }
    }

    /// A draft on one SIM and a caller on the other: the lease changes its
    /// owner without a second one, and the caller can be answered.
    #[test]
    fn the_lease_of_a_draft_passes_to_a_caller_on_the_other_line() {
        for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
            let tmp = synthetic();
            let (mut t, journal) = Transport::interface_fixture(owner);
            let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
            let (mut r, _) = single(owner);
            let mut serial = 0;
            r.owner = other;
            let draft = r.draft();
            r.owner = owner;
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            let first = audio.focus.unwrap();
            assert_eq!(first.owner, other);
            assert!(audio.blocked(owner));
            let id = r.incoming();
            assert_eq!(r.state(draft), support::Phase::Ended);
            wait(|| {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                audio.focus.is_some_and(|f| f.owner == owner)
            });
            assert!(!journal.join(format!("pending.{:016x}", first.tag)).exists());
            assert_eq!(fs::read_dir(&journal).unwrap().count(), 1);
            assert!(!audio.blocked(owner));
            assert!(r.req(R::Answer(id)).unwrap().intent.is_some());
            fs::remove_dir_all(&journal).unwrap();
        }
    }

    /// Log of 24.12.2026: a call on one SIM, then at once a caller on the
    /// other. The modem confirms the media for the previous line, the call is
    /// active only with the first packet, and the helper which was started
    /// ahead can be gone by then. The call had no voice and no headset.
    #[test]
    fn a_call_after_any_other_has_its_voice_and_headset() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Ahead {
            Works,
            GoneBeforeActive,
            GoneAfterActive,
        }
        use Ahead::*;
        for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
            for before_incoming in [false, true] {
                for second in [
                    None,
                    Some(Works),
                    Some(GoneBeforeActive),
                    Some(GoneAfterActive),
                ] {
                    let case = (owner.slot, peer.slot, before_incoming, second);
                    let tmp = synthetic();
                    let has = |name: &str| tmp.0.join(name).exists();
                    let (mut t, journal) = Transport::interface_fixture(owner);
                    let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
                    let (mut r, _) = single(owner);
                    r.owner = peer;
                    r.online();
                    r.s.refresh_worker(peer, 79, false, true, true).unwrap();
                    r.owner = owner;
                    let mut serial = 0;

                    // The first call, in either direction, with its end.
                    let first = if before_incoming {
                        let id = r.incoming();
                        let answer = token(r.req(R::Answer(id)).unwrap());
                        let _ = r.write(answer);
                        let active = N::Voice(E::Active);
                        let _ = r.worker(Some(id), active, Some(answer.serial)).unwrap();
                        id
                    } else {
                        r.active()
                    };
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    wait(|| has("voice.ready"));
                    let bye = token(r.req(R::Hangup(first)).unwrap());
                    let _ = r.write(bye);
                    wait(|| {
                        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                        audio.focus.is_none()
                    });
                    for name in ["voice.ready", "voice.done"] {
                        fs::remove_file(tmp.0.join(name)).unwrap();
                    }

                    r.owner = peer;
                    let id = if let Some(ahead) = second {
                        match ahead {
                            Works => {}
                            GoneBeforeActive => {
                                fs::write(tmp.0.join("receive.mode"), "refuse").unwrap()
                            }
                            GoneAfterActive => {
                                fs::write(tmp.0.join("receive.mode"), "exit").unwrap()
                            }
                        }
                        let id = r.incoming();
                        let answer = token(r.req(R::Answer(id)).unwrap());
                        let _ = r.start(answer);
                        let _ = r.finish(answer, Outcome::Confirmed);
                        assert!(r.s.prepare_receive(&r.b, peer, 79, r.now), "{case:?}");
                        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                        wait(|| has("receive.ready"));
                        if ahead == GoneBeforeActive {
                            wait(|| {
                                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                                audio.io.session(Helper::Voice).is_none()
                            });
                        }
                        // The first packet takes 0.3 to 0.45 s. The loop of the
                        // service turns many times until then.
                        for _ in 0..45 {
                            std::thread::sleep(Duration::from_millis(10));
                            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                        }
                        assert!(!audio.talking(id));
                        let active = N::Voice(E::Active);
                        let _ = r.worker(Some(id), active, Some(answer.serial)).unwrap();
                        id
                    } else {
                        r.active()
                    };
                    let usual = second.is_none_or(|a| a != Works);
                    let name = if usual {
                        "voice.ready"
                    } else {
                        "receive.granted"
                    };
                    wait(|| {
                        audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                        has(name)
                    });
                    assert!(audio.talking(id), "{case:?}");
                    assert!(!audio.blocked(peer), "{case:?}");
                    let time = super::super::super::now().unwrap();
                    assert!(audio.headset_candidate(time).is_some(), "{case:?}");
                    assert_eq!(audio.get().unwrap().headset_refusal(), None);
                    drop((audio, t));
                    let _ = fs::remove_dir_all(&journal);
                }
            }
        }
    }

    /// Calls without a pause in between, on one and the same service. The way
    /// to the modem can still be shut from the call before. Returns how often
    /// a helper gave up.
    fn rapid(calls: usize, patience: u32) -> usize {
        const GAPS: [u64; 6] = [0, 200, 500, 1000, 2000, 3000];
        const SHUT: [u64; 5] = [0, 300, 900, 2500, 1500];
        let tmp = synthetic();
        let has = |name: &str| tmp.0.join(name).exists();
        fs::write(tmp.0.join("patience"), patience.to_string()).unwrap();
        let (mut t, journal) = Transport::interface_fixture(ONE);
        let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
        let mut r = Rig::new(ONE, true);
        r.epoch = Some(79);
        for line in [ONE, TWO] {
            r.owner = line;
            r.online();
            r.s.refresh_worker(line, 79, false, true, true).unwrap();
        }
        r.owner = ONE;
        let mut serial = 0;
        for n in 0..calls {
            let gap = GAPS[n % 6];
            let shut = SHUT[n % 5];
            let other = n / 6 % 2 == 1;
            let incoming = n / 12 % 2 == 1;
            let case = (n, gap, shut, other, incoming);
            if other {
                r.owner = if r.owner == ONE { TWO } else { ONE };
            }
            let owner = r.owner;
            for name in ["voice.ready", "receive.ready", "receive.granted"] {
                let _ = fs::remove_file(tmp.0.join(name));
            }
            // SPEECH_OFF of this call, and the way after it.
            fs::write(tmp.0.join("ending"), format!("{} {shut}", 20 + n % 3 * 60)).unwrap();
            let begin = Instant::now();
            let ready = |audio: &mut Controller, t: &mut Transport, r: &Rig, serial: &mut u64| {
                wait(|| {
                    audio.sync(t, &r.b, &r.s, serial).unwrap();
                    audio.speech_ready(owner)
                });
            };
            let (id, dial) = if incoming {
                let id = r.incoming();
                let answer = token(r.req(R::Answer(id)).unwrap());
                let _ = r.start(answer);
                let _ = r.finish(answer, Outcome::Confirmed);
                assert!(r.s.prepare_receive(&r.b, owner, 79, r.now), "{case:?}");
                ready(&mut audio, &mut t, &r, &mut serial);
                assert!(!has("receive.granted"), "{case:?}");
                let active = N::Voice(E::Active);
                let _ = r.worker(Some(id), active, Some(answer.serial)).unwrap();
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    has("receive.granted")
                });
                (id, None)
            } else {
                let id = r.draft();
                let dial = token(r.req(R::Start(id)).unwrap());
                let _ = r.start(dial);
                let _ = r.finish(dial, Outcome::Confirmed);
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                let _ = r.out(dial.serial, CallEvent::Ringing);
                ready(&mut audio, &mut t, &r, &mut serial);
                assert_eq!(audio.get().unwrap().active_call(), None);
                // The headset does not wait for the answer.
                let time = super::super::super::now().unwrap();
                assert!(audio.headset_candidate(time).is_some(), "{case:?}");
                let _ = r.out(dial.serial, CallEvent::Active);
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                (id, Some(dial.serial))
            };
            // The end of the last helper, what it left, and the new start.
            let took = begin.elapsed();
            let tried = audio.get().unwrap().revivals();
            assert!(took.as_millis() < 3600, "{case:?} {took:?} {tried}");
            assert!(audio.talking(id) && audio.speech_ready(owner), "{case:?}");
            let time = super::super::super::now().unwrap();
            assert!(audio.headset_candidate(time).is_some(), "{case:?}");
            if patience >= 5000 {
                assert_eq!(audio.get().unwrap().revivals(), 0, "{case:?}");
            }
            let gone = N::Voice(match dial {
                Some(dial) => E::Outgoing {
                    dial,
                    event: CallEvent::Ended("remote".into()),
                },
                None => E::Ended("remote".into()),
            });
            let _ = r.worker(Some(id), gone, dial).unwrap();
            let _ = r.req(R::Delete(id)).unwrap();
            // As the bus does after every turn.
            r.b.drain().for_each(drop);
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            assert!(!audio.speech_ready(owner), "{case:?}: is ending");
            let until = Instant::now() + Duration::from_millis(gap);
            while Instant::now() < until {
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let failed = fs::read(tmp.0.join("gave-up")).map_or(0, |log| log.len());
        drop((audio, t));
        let _ = fs::remove_dir_all(&journal);
        failed
    }

    /// Log of 25.12.2026: the third call in a row was answered without a voice.
    /// A22X_RAPID gives the number of calls for a long run.
    #[test]
    fn calls_without_a_pause_all_have_a_voice_before_the_answer() {
        let calls = std::env::var("A22X_RAPID").map_or(24, |n| n.parse().unwrap());
        assert_eq!(rapid(calls, 5000), 0);
    }

    /// The same with helpers which give up after 0.5 s, as they did then: the
    /// service starts them again before anybody has answered.
    #[test]
    fn a_helper_which_gives_up_is_replaced_while_the_call_rings() {
        assert!(rapid(24, 500) > 0);
    }

    /// The helper is killed with a headset request open, before it has read it
    /// or on the headset, in both directions and on both SIMs. The voice is
    /// back within a second, and so is the headset. Then the same at the very
    /// end of a call: the next one has its voice.
    #[test]
    fn a_killed_helper_costs_no_call_its_voice() {
        let clock = || super::super::super::clock().unwrap().monotonic_ns;
        let kill = |tmp: &dir::Temp| {
            let pid = fs::read_to_string(tmp.0.join("voice.pid")).unwrap();
            fs::remove_file(tmp.0.join("voice.ready")).unwrap();
            // The child of this very test, not reaped yet.
            let killed = std::process::Command::new("kill")
                .args(["-9", &pid])
                .status();
            assert!(killed.unwrap().success());
        };
        for owner in [ONE, TWO] {
            for (rings, linked) in [(false, false), (false, true), (true, false), (true, true)] {
                let case = (owner.slot, rings, linked);
                let tmp = synthetic();
                let has = |name: &str| tmp.0.join(name).exists();
                let (mut t, journal) = Transport::interface_fixture(owner);
                let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
                let mut r = Rig::new(owner, true);
                r.epoch = Some(79);
                r.online();
                r.s.refresh_worker(owner, 79, false, true, true).unwrap();
                let mut serial = 0;
                let dial = |r: &mut Rig| {
                    let id = r.draft();
                    let dial = token(r.req(R::Start(id)).unwrap());
                    let _ = r.start(dial);
                    let _ = r.finish(dial, Outcome::Confirmed);
                    let _ = r.out(dial.serial, CallEvent::Ringing);
                    (id, dial.serial)
                };
                let (id, call) = dial(&mut r);
                if !rings {
                    let _ = r.out(call, CallEvent::Active);
                }
                let voice = |audio: &mut Controller, t: &mut Transport, r: &Rig, n: &mut u64| {
                    wait(|| {
                        audio.sync(t, &r.b, &r.s, n).unwrap();
                        has("voice.ready") && audio.speech_ready(owner)
                    });
                };
                voice(&mut audio, &mut t, &r, &mut serial);
                let mut request = 100;
                let mut headset = |audio: &mut Controller, t: &mut Transport| {
                    request += 1;
                    let monotonic_ns = clock();
                    let on = Request::SetBluetooth {
                        on: true,
                        monotonic_ns,
                    };
                    assert_eq!(
                        audio.request(t, request, Some(owner), on),
                        Ok(true),
                        "{case:?}"
                    );
                    if linked {
                        let word = format!("{monotonic_ns} active\n");
                        fs::write(tmp.0.join(STATUS), word).unwrap();
                    }
                };
                headset(&mut audio, &mut t);
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                assert_eq!(audio.properties().bluetooth_active, linked, "{case:?}");
                kill(&tmp);
                let begin = Instant::now();
                voice(&mut audio, &mut t, &r, &mut serial);
                assert!(begin.elapsed() < Duration::from_secs(1), "{case:?}");
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    !audio.properties().bluetooth_blocked && !audio.blocked(owner)
                });
                if rings {
                    let _ = r.out(call, CallEvent::Active);
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                }
                assert!(audio.talking(id) && audio.speech_ready(owner), "{case:?}");
                headset(&mut audio, &mut t);

                // The end of the call, and the helper dies with it.
                kill(&tmp);
                let ended = N::Voice(E::Outgoing {
                    dial: call,
                    event: CallEvent::Ended("remote".into()),
                });
                let _ = r.worker(Some(id), ended, Some(call)).unwrap();
                let _ = r.req(R::Delete(id)).unwrap();
                r.b.drain().for_each(drop);
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    audio.io.session(Helper::Voice).is_none() && !audio.stopping
                });
                let (id, call) = dial(&mut r);
                voice(&mut audio, &mut t, &r, &mut serial);
                let _ = r.out(call, CallEvent::Active);
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    !audio.blocked(owner)
                });
                assert!(audio.talking(id), "{case:?}");
                drop((audio, t));
                let _ = fs::remove_dir_all(&journal);
            }
        }
    }

    /// Killed with the end of its call. The next call is one of the other SIM,
    /// at once or later, and nobody was there to clean up for it.
    #[test]
    fn a_killed_helper_keeps_no_sound_from_the_other_sim() {
        for (first, second) in [(ONE, TWO), (TWO, ONE)] {
            for at_once in [false, true] {
                let case = (first.slot, at_once);
                let tmp = synthetic();
                let has = |name: &str| tmp.0.join(name).exists();
                let (mut t, journal) = Transport::interface_fixture(first);
                let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
                let mut r = Rig::new(first, true);
                r.epoch = Some(79);
                for line in [second, first] {
                    r.owner = line;
                    r.online();
                    r.s.refresh_worker(line, 79, false, true, true).unwrap();
                }
                let call =
                    |r: &mut Rig, audio: &mut Controller, t: &mut Transport, serial: &mut u64| {
                        let id = r.draft();
                        let dial = token(r.req(R::Start(id)).unwrap());
                        let _ = r.start(dial);
                        let _ = r.finish(dial, Outcome::Confirmed);
                        let _ = r.out(dial.serial, CallEvent::Ringing);
                        let _ = r.out(dial.serial, CallEvent::Active);
                        let begin = Instant::now();
                        wait(|| {
                            audio.sync(t, &r.b, &r.s, serial).unwrap();
                            has("voice.ready") && audio.speech_ready(r.owner) && audio.talking(id)
                        });
                        assert!(begin.elapsed() < Duration::from_secs(1), "{case:?}");
                        (id, dial.serial)
                    };
                fs::write(tmp.0.join("voice.mode"), "ignore").unwrap();
                let mut n = 0;
                let (id, dial) = call(&mut r, &mut audio, &mut t, &mut n);
                let on = Request::SetBluetooth {
                    on: true,
                    monotonic_ns: super::super::super::clock().unwrap().monotonic_ns,
                };
                assert_eq!(audio.request(&mut t, 100, Some(first), on), Ok(true));
                let ended = CallEvent::Ended("remote".into());
                let ended = N::Voice(E::Outgoing { dial, event: ended });
                let _ = r.worker(Some(id), ended, Some(dial)).unwrap();
                let _ = r.req(R::Delete(id)).unwrap();
                r.b.drain().for_each(drop);
                n = 200;
                // It is asked to stop, does not, and is killed.
                audio.sync(&mut t, &r.b, &r.s, &mut n).unwrap();
                fs::remove_file(tmp.0.join("voice.mode")).unwrap();
                let pid = fs::read_to_string(tmp.0.join("voice.pid")).unwrap();
                fs::remove_file(tmp.0.join("voice.ready")).unwrap();
                let killed = std::process::Command::new("kill")
                    .args(["-9", &pid])
                    .status();
                assert!(killed.unwrap().success());
                if !at_once {
                    wait(|| {
                        audio.sync(&mut t, &r.b, &r.s, &mut n).unwrap();
                        audio.focus.is_none()
                    });
                    assert!(has("clean.done"), "the driver is still in use");
                    assert!(audio.idle() && !audio.blocked(first) && !audio.blocked(second));
                }
                r.owner = second;
                let _ = call(&mut r, &mut audio, &mut t, &mut n);
                assert!(!audio.blocked(second), "{case:?}");
                drop((audio, t));
                let _ = fs::remove_dir_all(&journal);
            }
        }
    }

    /// A modem which does not confirm the speech channel is no ready one.
    #[test]
    fn a_silent_modem_is_never_ready() {
        let tmp = synthetic();
        fs::write(tmp.0.join("mute-modem"), "").unwrap();
        let (mut t, journal) = Transport::interface_fixture(ONE);
        let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
        let (mut r, _) = single(ONE);
        let mut serial = 0;
        let id = r.active();
        for _ in 0..50 {
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(audio.talking(id) && !audio.speech_ready(ONE) && !audio.speech_ready(TWO));
        drop((audio, t));
        let _ = fs::remove_dir_all(&journal);
    }

    /// The order of events on the phone, with real processes: an incoming call
    /// after one on either SIM, the ACK before or after the first packet. The
    /// voice is there at once, and it is the helper which was prepared.
    #[test]
    fn an_incoming_call_has_its_voice_at_once_whatever_comes_first() {
        use support::{ims::client::LegState, A};
        for (owner, peer) in [(ONE, TWO), (TWO, ONE), (ONE, ONE), (TWO, TWO)] {
            for ack_first in [false, true] {
                let case = (owner.slot, peer.slot, ack_first);
                let tmp = synthetic();
                let has = |name: &str| tmp.0.join(name).exists();
                let (mut t, journal) = Transport::interface_fixture(owner);
                let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
                let mut r = Rig::new(owner, true);
                r.epoch = Some(79);
                for line in [ONE, TWO] {
                    r.owner = line;
                    r.online();
                    r.s.refresh_worker(line, 79, false, true, true).unwrap();
                }
                r.owner = owner;
                let mut serial = 0;
                let first = r.active();
                let _ = r.leg(A, LegState::Active, None);
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                wait(|| has("voice.ready"));
                let gone = N::Voice(E::Leg {
                    key: A,
                    state: LegState::Ended,
                    detail: Some("remote".into()),
                });
                let _ = r.worker(Some(first), gone, None).unwrap();
                let _ = r.send(E::MultiDone);
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    audio.focus.is_none()
                });
                fs::remove_file(tmp.0.join("voice.ready")).unwrap();

                r.owner = peer;
                let id = r.incoming();
                let answer = token(r.req(R::Answer(id)).unwrap());
                let _ = r.start(answer);
                let _ = r.finish(answer, Outcome::Confirmed);
                assert!(r.s.prepare_receive(&r.b, peer, 79, r.now), "{case:?}");
                audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                wait(|| has("receive.ready"));
                let staged = audio.io.session(Helper::Voice);
                let active = N::Voice(E::Active);
                let _ = r.worker(Some(id), active, Some(answer.serial)).unwrap();
                if !ack_first {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                }
                let key = support::ims::client::LegKey {
                    position: 1,
                    serial: A.serial + 1,
                };
                let _ = r.leg(key, LegState::Active, None);
                let start = Instant::now();
                wait(|| {
                    audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
                    has("receive.granted")
                });
                assert!(start.elapsed() < Duration::from_millis(500), "{case:?}");
                assert!(audio.talking(id), "{case:?}");
                assert_eq!(audio.io.session(Helper::Voice), staged, "{case:?}");
                assert!(!has("voice.ready"), "{case:?}: no second helper");
                assert_eq!(audio.get().unwrap().revivals(), 0);
                drop((audio, t));
                let _ = fs::remove_dir_all(&journal);
            }
        }
    }

    /// A helper which can never work is tried again with pauses for as long as
    /// the call lives, and the journal says why the headset has no voice.
    #[test]
    fn a_voice_which_always_ends_is_tried_with_pauses_and_a_reason() {
        let tmp = synthetic();
        fs::write(tmp.0.join("voice.mode"), "exit").unwrap();
        let (mut t, journal) = Transport::interface_fixture(ONE);
        let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
        let (mut r, _) = single(ONE);
        let mut serial = 0;
        let _ = r.active();
        let start = Instant::now();
        wait(|| {
            audio.sync(&mut t, &r.b, &r.s, &mut serial).unwrap();
            audio
                .get()
                .is_some_and(|s| s.revivals() == 4 && s.session(Helper::Voice).is_none())
        });
        // At once, after 0.5 s, and twice after 1 s.
        assert!(start.elapsed() >= Duration::from_millis(2500));
        let state = audio.get().unwrap();
        assert_eq!(state.headset_refusal(), Some("no voice helper runs"));
        assert!(state.deadline_ns().is_some(), "and once more");
        assert!(audio.blocked(ONE));
        assert!(!audio.speech_ready(ONE));
        audio.roster.list = vec![a22x_audio_core::Headset {
            address: a22x_audio_core::Address([1; 6]),
            name: "Buds".into(),
            watch: false,
        }];
        audio.explain(1);
        assert!(audio.without.is_some_and(|w| !w.2));
        audio.explain(1 + super::super::super::EXPLAIN_NS);
        assert!(audio.without.is_some_and(|w| w.2));
        audio.roster.list.clear();
        audio.explain(3 * super::super::super::EXPLAIN_NS);
        assert!(audio.without.is_none());
        drop((audio, t));
        let _ = fs::remove_dir_all(&journal);
    }

    #[test]
    fn late_reverted_after_blocked_during_an_incoming_ims_call() {
        incoming(ONE, Terminal::BlockedDuringCall);
    }

    #[test]
    fn late_reverted_after_blocked_at_ims_hangup() {
        incoming(ONE, Terminal::BlockedAtStop);
    }

    #[test]
    fn a_reverted_receipt_can_neither_end_an_active_call_nor_skip_shutdown() {
        incoming(ONE, Terminal::RevertedDuringCall);
        incoming(ONE, Terminal::BlockedAtShutdown);
    }

    #[test]
    fn an_exact_receipt_before_reap_or_after_silence_releases_both_slots() {
        for owner in [ONE, TWO] {
            incoming(owner, Terminal::RevertedAtStop);
            incoming(owner, Terminal::NoReceipt);
        }
    }
}

/// A slot without a usable card has no line, and its calls for help speak all
/// the same: turn after turn, and the second one as well as the first. The
/// helper is a real process of the synthetic kind.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_call_for_help_without_a_card_keeps_its_sound() {
    use super::super::{AudioIo, Controller, Transport};
    use a22x_telephony::{
        backend::Backend,
        subscription::{Line, LineState},
    };
    use a22x_voice_service::{cs, Event as Voice, Gate, Intent, Service};

    for owner in [ONE, TWO] {
        for state in [LineState::Absent, LineState::Pin, LineState::Puk] {
            let mut b = Backend::new(std::num::NonZeroU32::new(1).unwrap());
            b.update_line(Line { owner, state }).unwrap();
            b.open_help(owner).unwrap();
            let mut s = Service::new(true, false);
            s.seed(owner, 0).unwrap();
            s.registration(owner, false, false, false).unwrap();
            s.set_gate(Gate {
                owns_bus_name: true,
                present: true,
                local_audio_ready: true,
                limited: true,
                sec_floor: Some(1),
                ..Default::default()
            });
            let tmp = focus::synthetic();
            let voice = tmp.0.join("voice.ready");
            let (mut t, _journal) = Transport::interface_fixture(owner);
            let mut audio = Controller::new(AudioIo::open_selected(tmp.config()).unwrap());
            let mut count = 0;
            for call in 0..2 {
                let at = 10 * call + 1;
                let id = s
                    .prepare(&mut b, owner, at, at, cs::Request::Create("112"))
                    .unwrap()
                    .created
                    .unwrap();
                let started = s
                    .prepare(&mut b, owner, at + 1, at, cs::Request::Start(id))
                    .unwrap();
                let Some(Intent::Cs(cs::Intent::Submit { ticket, .. })) = started.intent else {
                    panic!("no dial")
                };
                let outcome = Outcome::Confirmed;
                let sent = Voice::Cs(cs::Event::Receipt { ticket, outcome });
                let _ = s.observe(&mut b, owner, at + 1, sent).unwrap();
                let live = [2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0];
                let live = cs::wire::Frame::new(2 * call + 1, &live).unwrap();
                let live = Voice::Cs(cs::Event::Frame(live));
                let _ = s.observe(&mut b, owner, at + 2, live).unwrap();
                focus::wait(|| {
                    audio.sync(&mut t, &b, &s, &mut count).unwrap();
                    voice.exists()
                });
                for _ in 0..5 {
                    audio.sync(&mut t, &b, &s, &mut count).unwrap();
                    assert!(!audio.retiring && audio.owner() == Some(owner));
                    for helper in [Helper::Voice, Helper::Inhibit] {
                        let on = audio.io.session(helper).is_some();
                        assert!(on, "{state:?} {helper:?} call {call}");
                    }
                }
                let over = cs::wire::Frame::new(2 * call + 2, &[2, 5, 3, 0, 0, 1, 4, 0]).unwrap();
                let over = Voice::Cs(cs::Event::Frame(over));
                let _ = s.observe(&mut b, owner, at + 3, over).unwrap();
                focus::wait(|| {
                    audio.sync(&mut t, &b, &s, &mut count).unwrap();
                    audio.focus.is_none()
                });
                assert!(audio.idle() && audio.io.session(Helper::Voice).is_none());
                let _ = std::fs::remove_file(&voice);
            }
        }
    }
}
