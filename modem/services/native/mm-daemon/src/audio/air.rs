// SPDX-License-Identifier: GPL-2.0-or-later
//! The audio controller decides about a call over Wi-Fi as about any other.
//! Its effects go to the process in the session of the user, and the helper
//! which moves the sound of the modem never starts.
use crate::wifi_sound::{self as sound, Voice};
use a22x_audio_core::{
    Address, Bearer, Binding, Calls, Command, Control, Effect, Helper, Outcome, Route, Session,
    Signal,
};
use std::{cell::RefCell, rc::Rc};

pub(crate) type Shared = Rc<RefCell<Voice>>;

pub(super) struct Air {
    voice: Shared,
    lines: [Option<Binding>; 2],
    /// The present calls have their sound here. Decided with the first one,
    /// and kept to the end of the last.
    owner: Option<Binding>,
    /// In place of the helper process.
    session: Option<Session>,
    held: bool,
    /// The last roster had a call.
    calls: bool,
    /// For a request which names no headset.
    headset: Option<Address>,
}

/// What an effect has come to, and the last word about a headset.
pub(super) type Done = (Outcome, Option<String>);

impl Air {
    pub(super) fn new(voice: Shared) -> Self {
        Self {
            voice,
            lines: [None; 2],
            owner: None,
            session: None,
            held: false,
            calls: false,
            headset: None,
        }
    }

    /// The one which the controller would take without a word of the person.
    pub(super) fn aim(&mut self, headset: Option<Address>) {
        self.headset = headset;
    }

    pub(super) fn serves(&self, session: Session) -> bool {
        self.session == Some(session)
    }

    pub(super) fn status(&self) -> Option<String> {
        self.voice.borrow().headset()
    }

    pub(super) fn set(&mut self, lines: [Option<Binding>; 2]) {
        self.lines = lines;
    }

    /// Before the effects of a new roster.
    pub(super) fn follow(&mut self, owner: Binding, calls: Calls<'_>) {
        self.calls = !calls.list.is_empty();
        if self.session.is_none() && !calls.list.is_empty() {
            let ims =
                calls.volte_path.is_some() && calls.list.iter().all(|c| c.bearer != Bearer::Cs);
            let here = ims && self.lines[owner.slot as usize] == Some(owner);
            self.owner = here.then_some(owner);
        }
        if self.owner == Some(owner)
            && std::mem::replace(&mut self.held, calls.peer_hold) != calls.peer_hold
        {
            self.voice.borrow_mut().hold(calls.peer_hold);
        }
    }

    pub(super) fn execute(&mut self, effect: &Effect) -> Option<Done> {
        if self.owner != Some(effect.ticket.binding()) {
            return None;
        }
        let mut voice = self.voice.borrow_mut();
        let mut status = None;
        let ok = match effect.command {
            // The files of the other helper are written as well. Nobody
            // reads them, and their owner cleans them up in every case.
            Command::Control(control) => {
                // After the last call the devices go back with the lease.
                let to = match control {
                    Some(Control {
                        bt: Some(token),
                        headset,
                        ..
                    }) => match headset.or(self.headset) {
                        Some(address) => sound::Route::Headset(token, address),
                        // Several, or only a watch. Nobody has moved.
                        None => voice.refuse(token),
                    },
                    Some(c) if c.route == Route::Speaker => sound::Route::Loud,
                    _ => sound::Route::Quiet,
                };
                if self.calls {
                    voice.route(to);
                }
                voice.mute(control.is_some_and(|c| c.mute));
                return None;
            }
            Command::Ringback(on) => {
                voice.ring(on);
                return None;
            }
            // The media themselves start with the dialog. This is only the
            // lease of the controller.
            Command::Start(session) | Command::PrepareReceive { session, .. }
                if session.helper == Helper::Voice =>
            {
                self.session = Some(session);
                true
            }
            Command::ActivateReceive(session) if self.session == Some(session) => true,
            Command::Stop { session, .. } if self.session == Some(session) => {
                self.session = None;
                voice.route(sound::Route::Rest);
                status = voice.end_headset();
                true
            }
            Command::Dtmf {
                signal: Signal::Ims { event },
                ..
            } => Signal::ims_key(event).is_ok_and(|key| voice.key(key)),
            _ => return None,
        };
        let outcome = if ok {
            Outcome::Confirmed
        } else {
            Outcome::Rejected
        };
        Some((outcome, status))
    }
}

#[cfg(test)]
#[path = "air_tests.rs"]
mod tests;
