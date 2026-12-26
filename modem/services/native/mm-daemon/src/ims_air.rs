// SPDX-License-Identifier: GPL-2.0-or-later
//! A line whose IMS runs through the operator's ePDG. It has the same worker,
//! the same dialogs and the same calls as over the cell. Only three things
//! are different: the way of the packets, the evidence that the way stands,
//! and who carries the sound.
//!
//! The Wi-Fi provider owns the tunnel and the sound, the client of the line
//! owns the registration. This cell is all that they share.
use a22x_ims_runtime::{service::dispatch::cp, Binding};
use a22x_ims_worker::session::Session;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Order {
    Start(cp::Sound),
    Stop,
}

pub(crate) struct Air {
    owner: Binding,
    session: Session,
    /// From the provider: the tunnel stands.
    pub(crate) up: bool,
    /// From the provider: withdraw the registration and let go of the net.
    pub(crate) leave: bool,
    /// From the client: the registrar and the worker agree.
    pub(crate) registered: bool,
    /// The last refusal of the registrar.
    pub(crate) refused: Option<u16>,
    /// From the client: nothing of it is left on this way.
    pub(crate) gone: bool,
    /// From the provider: somebody can carry the voice of a call.
    pub(crate) sound: bool,
    /// For the sound, in this order.
    pub(crate) orders: VecDeque<Order>,
    /// Whether the last start has worked.
    pub(crate) verdict: Option<bool>,
    /// Counts the steps, as the numbers of the modem's answers do.
    step: u32,
}

pub(crate) type Shared = Rc<RefCell<Air>>;

/// What the executor does with one step of a call plan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    /// The step describes a state to a modem, which has no part here.
    Now(bool),
    /// The sound answers.
    Later,
}

impl Air {
    pub(crate) fn new(owner: Binding, session: Session) -> Shared {
        Rc::new(RefCell::new(Self {
            owner,
            session,
            up: true,
            leave: false,
            registered: false,
            refused: None,
            gone: false,
            sound: false,
            orders: VecDeque::new(),
            verdict: None,
            step: 0,
        }))
    }

    pub(crate) fn owner(&self) -> Binding {
        self.owner
    }

    /// The addresses while the way stands.
    pub(crate) fn session(&self) -> Option<Session> {
        self.up.then_some(self.session)
    }

    /// The client may go on, or start.
    pub(crate) fn serves(&self) -> bool {
        self.up && !self.leave
    }

    /// The number in front of the answer to this step.
    pub(crate) fn step(&mut self) -> u32 {
        self.step += 1;
        self.step
    }

    /// Carry out one step. A stop never fails: whoever has no sound any more
    /// has stopped.
    pub(crate) fn perform(&mut self, intent: &cp::Intent) -> Answer {
        if intent.command != cp::Command::Media {
            return Answer::Now(true);
        }
        self.verdict = None;
        match (intent.data.first(), &intent.sound) {
            (Some(2), _) => {
                self.orders.push_back(Order::Stop);
                Answer::Now(true)
            }
            (Some(1), Some(sound)) if self.up && sound.codec.is_some() => {
                self.orders.push_back(Order::Start(**sound));
                Answer::Later
            }
            _ => Answer::Now(false),
        }
    }
}

#[cfg(test)]
#[path = "ims_air_tests.rs"]
mod tests;
