//! Use the same committed voice roster and audio state as Work::audio_sync.
//! No audio device, command writer, connection or clock is involved.
use a22x_audio_core as audio;
use a22x_telephony::{
    backend::{Backend, Outcome},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use a22x_voice_service::{cs, Event, Gate, Intent, Service};
use std::num::NonZeroU32;

fn drain(
    state: &mut audio::State,
    owner: Binding,
    now: u64,
    mut update: audio::Update,
) -> Vec<audio::Signal> {
    let mut tones = vec![];
    for _ in 0..12 {
        assert!(update.fault.is_none());
        let Some(effect) = update.effect else {
            return tones;
        };
        assert_eq!(effect.ticket.binding(), owner);
        if let audio::Command::Dtmf { signal, .. } = effect.command {
            tones.push(signal);
        }
        update = state
            .observe(
                owner,
                now,
                audio::Event::Completed {
                    ticket: effect.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
    }
    panic!("media did not settle");
}

fn turn(slot: Slot, receipt: Option<Outcome>) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
    backend
        .update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    let mut voice = Service::new(true, false);
    voice.seed(owner, 0).unwrap();
    voice.registration(owner, true, false, false).unwrap();
    let gate = |tone_on| Gate {
        owns_bus_name: true,
        present: true,
        local_audio_ready: true,
        tone_on,
        sec_floor: Some(5),
        ..Default::default()
    };
    voice.set_gate(gate(false));
    for (sequence, command, kind, data) in [
        (1, 0x0202, 3, &[][..]),
        (2, 0x0206, 2, &[1, 0, 0, 1, 0, 1, 0, 0, 0][..]),
    ] {
        let _ = voice
            .observe(
                &mut backend,
                owner,
                1,
                Event::Cs(cs::Event::Frame(cs::wire::Frame {
                    sequence,
                    command,
                    kind,
                    data,
                })),
            )
            .unwrap();
    }
    let (active_owner, call) = voice.active(&backend).unwrap();
    assert_eq!(active_owner, owner);
    let mut audio = audio::State::new(owner);
    let sync = |media: &mut audio::State, voice: &Service, backend: &Backend, now| {
        let update = voice
            .audio_roster(backend)
            .unwrap()
            .apply(media, owner, now)
            .unwrap();
        assert!(drain(media, owner, now, update).is_empty());
    };
    sync(&mut audio, &voice, &backend, 1);
    let tone = voice
        .prepare(
            &mut backend,
            owner,
            1,
            1,
            a22x_voice_service::Request::SendDtmf { call, tones: "12" },
        )
        .unwrap()
        .intent
        .unwrap();
    let update = voice.send_tone(&backend, &mut audio, 1, tone).unwrap();
    assert!(matches!(
        drain(&mut audio, owner, 1, update).as_slice(),
        [audio::Signal::CsStart { ascii: b'1' }]
    ));
    // While the tone is on even a valid single-call hold must fail.
    assert!(audio.tone_on());
    voice.set_gate(gate(true));
    assert!(matches!(
        voice.prepare(&mut backend, owner, 2, 2, cs::Request::HoldAndAccept),
        Err(Error::InProgress)
    ));
    assert!(!voice.switching());
    let now = 1 + audio::ON_NS;
    let tick = audio.observe(owner, now, audio::Event::Tick).unwrap();
    assert!(matches!(
        drain(&mut audio, owner, now, tick).as_slice(),
        [audio::Signal::CsStop]
    ));
    assert!(!audio.tone_on());
    assert_eq!(audio.deadline_ns(), Some(now + audio::GAP_NS));
    voice.set_gate(gate(false));
    if let Some(outcome) = receipt {
        let request = voice
            .prepare(&mut backend, owner, 3, now, cs::Request::HoldAndAccept)
            .unwrap();
        assert_eq!(request.cancel_tones, Some(call));
        assert!(matches!(
            request.intent,
            Some(Intent::Cs(cs::Intent::Manage(_)))
        ));
        assert!(voice.switching());
        // Before the write, including a refused reservation.
        sync(&mut audio, &voice, &backend, now);
        let done = voice
            .observe(
                &mut backend,
                owner,
                now,
                Event::Cs(cs::Event::Management { serial: 3, outcome }),
            )
            .unwrap();
        let reply = done.reply.unwrap();
        assert_eq!((reply.binding, reply.serial), (owner, 3));
        assert_eq!(
            reply.result,
            match outcome {
                Outcome::Confirmed => Ok(()),
                Outcome::Unknown => Err(Error::Timeout),
                Outcome::Rejected => Err(Error::Rejected),
            }
        );
        assert_eq!(voice.switching(), outcome != Outcome::Rejected);
        assert_eq!(
            matches!(done.intent, Some(Intent::Cs(cs::Intent::Read(_)))),
            outcome == Outcome::Rejected
        );
        sync(&mut audio, &voice, &backend, now);
    }
    let next = now + audio::GAP_NS;
    let tick = audio.observe(owner, next, audio::Event::Tick).unwrap();
    let digits = drain(&mut audio, owner, next, tick);
    if receipt.is_none() {
        assert!(matches!(
            digits.as_slice(),
            [audio::Signal::CsStart { ascii: b'2' }]
        ));
        return;
    }
    assert!(digits.is_empty());
    if receipt != Some(Outcome::Rejected) {
        for ms in [799, 800, 1999, 2000, 2999, 3000, 3200] {
            let update = voice
                .observe(
                    &mut backend,
                    owner,
                    now + ms * 1_000_000,
                    Event::Cs(cs::Event::Tick),
                )
                .unwrap();
            assert!(update.reply.is_none());
            match update.intent {
                Some(Intent::Cs(cs::Intent::Read(query))) => {
                    assert!(matches!(ms, 800 | 2000));
                    assert_eq!((query.binding, query.serial), (owner, Some(3)));
                }
                None => assert!(!matches!(ms, 800 | 2000)),
                _ => panic!("a timer may request inventory only"),
            }
            assert!(voice.switching());
        }
        assert!(voice
            .prepare(
                &mut backend,
                owner,
                4,
                now + 3_201_000_000,
                cs::Request::HoldAndAccept
            )
            .is_err());
    }
}

#[test]
fn gap_cancels_the_old_conversation_even_if_the_write_is_refused() {
    for slot in Slot::ALL {
        for delivery in [
            None,
            Some(Outcome::Rejected),
            Some(Outcome::Unknown),
            Some(Outcome::Confirmed),
        ] {
            turn(slot, delivery);
        }
    }
}
