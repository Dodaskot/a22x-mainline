//! Use the same synthetic backend as the D18 voice tests. Only completion
//! receipts are simulated. No MM transport, helper process or bus is opened.
use crate::voice_fixture as support;

use super::{check_signal, roster};
#[cfg(all(feature = "service", not(feature = "guest")))]
use a22x_audio_io::Config;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "../../../../audio-io/tests/support/dir.rs"]
mod dir;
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
fn cs_dialing_stays_silent_and_grouped_ims_is_out_of_profile() {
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
        for selected in [true, false] {
            assert_eq!(roster(&r.b, &r.s, selected), Err(Error::Unsupported));
        }
    }
}
