// SPDX-License-Identifier: GPL-2.0-or-later
//! The real decisions of the audio controller for a call over Wi-Fi, and
//! what the process in the session of the user hears of them.
use super::*;
use crate::wifi_sound::tests::{ports, sound, Lab};
use a22x_audio_core::{Call, Event, Id, Phase, Request, State, Update};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Selection, Slot},
};
use std::num::NonZeroU32;

struct Phone {
    lab: Rc<RefCell<Voice>>,
    process: Lab,
    air: Air,
    state: State,
    owner: Binding,
    id: Id,
    now: u64,
    /// Effects which were left to the helpers of the modem.
    others: Vec<&'static str>,
}

impl Phone {
    fn new(over_wifi: bool) -> Self {
        let owner = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        let mut backend = Backend::new(NonZeroU32::MIN);
        let state = LineState::Home;
        backend.update_line(Line { owner, state }).unwrap();
        let id = backend
            .create_call(Selection::Explicit(owner.slot), "0".into())
            .unwrap();
        let (process, voice) = Lab::shared();
        let mut air = Air::new(voice.clone());
        air.set([None, over_wifi.then_some(owner)]);
        Self {
            lab: voice,
            process,
            air,
            state: State::new(owner),
            owner,
            id,
            now: 1,
            others: Vec::new(),
        }
    }

    fn finish(&mut self, mut update: Update) {
        while let Some(effect) = update.effect {
            let done = self.air.execute(&effect);
            if done.is_none() {
                self.others.push(match effect.command {
                    Command::Control(_) => "control",
                    Command::Ringback(_) => "tone",
                    Command::Start(s) | Command::PrepareReceive { session: s, .. }
                        if s.helper == Helper::Voice =>
                    {
                        "voice"
                    }
                    Command::Dtmf { .. } => "digit",
                    _ => "power",
                });
            }
            self.now += 1;
            let (outcome, status) = done.unwrap_or((Outcome::Confirmed, None));
            let done = Event::Completed {
                ticket: effect.ticket,
                outcome,
                status: status.as_deref(),
            };
            update = self.state.observe(self.owner, self.now, done).unwrap();
        }
    }

    fn roster(&mut self, phase: Option<Phase>, bearer: Bearer, peer_hold: bool) {
        let call = phase.map(|phase| Call {
            id: self.id,
            bearer,
            phase,
            closing: false,
        });
        let calls = Calls {
            list: call.as_slice(),
            volte_path: call.filter(|c| c.bearer != Bearer::Cs).map(|c| c.id),
            peer_hold,
            ..Calls::default()
        };
        self.air.follow(self.owner, calls);
        self.now += 1;
        let update = self
            .state
            .observe(self.owner, self.now, Event::Calls(calls));
        self.finish(update.unwrap());
    }

    fn ask(&mut self, request: Request<'_>) {
        self.now += 1;
        let update = self
            .state
            .prepare(self.owner, self.now, self.now, request)
            .unwrap();
        self.finish(update);
    }

    fn words(&self) -> Vec<String> {
        self.process.words_of(&self.lab.borrow())
    }
}

#[test]
fn a_call_over_wifi_never_starts_the_helper_of_the_modem() {
    let mut p = Phone::new(true);
    p.roster(Some(Phase::RingingOut), Bearer::Ims, false);
    assert_eq!(p.words(), ["route quiet", "ring 1"]);
    assert!(p.lab.borrow_mut().start(&sound(), ports().0));
    p.roster(Some(Phase::Active), Bearer::Ims, false);
    let words = p.words();
    assert!(words[0].starts_with("start ") && words.len() == 1);
    p.ask(Request::SetSpeaker(true));
    p.ask(Request::SetMute(true));
    p.ask(Request::SendDtmf {
        call: p.id,
        tones: "7",
    });
    assert_eq!(p.words(), ["route loud", "mute 1", "key 7"]);
    // The pause behind a digit is over.
    p.now += 1_000_000_000;
    let update = p.state.observe(p.owner, p.now, Event::Tick);
    p.finish(update.unwrap());
    // The peer holds us: it does not listen, and may play music.
    p.ask(Request::SetMute(false));
    p.roster(Some(Phase::Active), Bearer::Ims, true);
    p.roster(Some(Phase::Active), Bearer::Ims, false);
    assert_eq!(
        p.words(),
        ["mute 0", "way recvonly", "mute 1", "way sendrecv", "mute 0"]
    );
    // The dialog ends the media, and the controller its lease.
    p.lab.borrow_mut().stop();
    p.roster(None, Bearer::Ims, false);
    assert!(p.state.quiescent() && p.air.session.is_none());
    assert_eq!(p.words(), ["stop", "route rest"]);
    assert!(!p.others.iter().any(|o| matches!(*o, "voice" | "digit")));
    assert!(p.others.contains(&"power") && p.others.contains(&"control"));
}

/// The same line can have a circuit call, for example an emergency call.
#[test]
fn a_call_of_the_modem_keeps_the_helper_of_the_modem() {
    for (over_wifi, bearer) in [(true, Bearer::Cs), (false, Bearer::Ims)] {
        let mut p = Phone::new(over_wifi);
        p.roster(Some(Phase::Active), bearer, false);
        p.ask(Request::SetMute(true));
        p.roster(None, bearer, false);
        assert!(p.others.contains(&"voice"));
        assert!(p.words().is_empty());
    }
}

/// Losing the registration does not move the sound of a running call.
#[test]
fn the_place_of_the_sound_is_decided_once_per_call() {
    let mut p = Phone::new(true);
    p.roster(Some(Phase::Active), Bearer::Ims, false);
    assert!(p.air.session.is_some());
    p.air.set([None, None]);
    p.roster(Some(Phase::Active), Bearer::Ims, true);
    p.roster(None, Bearer::Ims, false);
    assert!(p.air.session.is_none() && !p.others.contains(&"voice"));
    p.roster(Some(Phase::Active), Bearer::Ims, false);
    assert!(p.others.contains(&"voice"));
}

/// The decisions are the ones of any call, and the process carries them out.
#[test]
fn a_headset_takes_the_call_and_gives_it_back() {
    let mut p = Phone::new(true);
    let address = Address::parse("00:11:22:33:44:55").unwrap();
    p.air.aim(Some(address));
    p.roster(Some(Phase::Active), Bearer::Ims, false);
    assert!(p.lab.borrow_mut().start(&sound(), ports().0));
    let _ = p.words();
    let poll = |p: &mut Phone| {
        p.now += 1;
        let session = p.state.session(Helper::Voice).unwrap();
        assert!(p.air.serves(session));
        let status = p.air.status();
        let status = status.as_deref();
        let event = Event::BluetoothPoll { session, status };
        let update = p.state.observe(p.owner, p.now, event).unwrap();
        p.finish(update);
        p.state.properties()
    };
    let on = |token| Request::SetBluetooth {
        on: true,
        monotonic_ns: token,
    };
    p.now = 100;
    p.ask(on(50));
    assert_eq!(p.words(), ["route headset 50 00:11:22:33:44:55"]);
    let now = poll(&mut p);
    assert!(now.bluetooth_requested && !now.bluetooth_active);
    p.process.answer(&mut p.lab.borrow_mut(), "route 50 active");
    assert!(poll(&mut p).bluetooth_active);
    // The microphone has its own switch and does not touch the headset.
    p.ask(Request::SetMute(true));
    assert_eq!(p.words(), ["mute 1"]);
    // It is gone, and the process has moved the call to the earpiece.
    p.process
        .answer(&mut p.lab.borrow_mut(), "route 50 reverted");
    let now = poll(&mut p);
    assert!(!now.bluetooth_requested && !now.bluetooth_blocked);
    assert_eq!(p.words(), ["route quiet"]);
    // The person asks again, and then takes the loudspeaker.
    p.ask(on(60));
    p.process.answer(&mut p.lab.borrow_mut(), "route 60 active");
    assert!(poll(&mut p).bluetooth_active);
    p.ask(Request::SetSpeaker(true));
    let words = p.words();
    assert_eq!(words[0], "route headset 60 00:11:22:33:44:55");
    assert_eq!(words.last().unwrap(), "route loud");
    p.process
        .answer(&mut p.lab.borrow_mut(), "route 60 reverted");
    assert!(!poll(&mut p).bluetooth_blocked);
    // A call which ends on the headset leaves nothing behind.
    p.ask(on(90));
    p.process.answer(&mut p.lab.borrow_mut(), "route 90 active");
    assert!(poll(&mut p).bluetooth_active);
    p.lab.borrow_mut().stop();
    p.roster(None, Bearer::Ims, false);
    assert!(p.state.quiescent() && p.air.status().is_none());
    assert_eq!(p.words().last().unwrap(), "route rest");
}
