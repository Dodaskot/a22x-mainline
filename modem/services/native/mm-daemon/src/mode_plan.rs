// SPDX-License-Identifier: GPL-2.0-or-later
//! The synchronous policy runs on value types only. It never borrows a
//! connection, descriptor, command authority or credential from the owner.
use a22x_mode_control::{run_boot_cap, run_release, run_selected, Action, Port, Snapshot, Submit};
use a22x_network_core::{
    dds::executor::{Authorization, Report},
    Slot,
};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::thread::{Builder, JoinHandle};

pub(super) enum Request {
    Read(u64),
    Send(Submit, u64),
    End(Option<Report>),
}

enum Answer {
    Sample(Box<Snapshot>),
    Submitted,
}

struct Policy {
    owner: Sender<Request>,
    replies: Receiver<Answer>,
}

impl Port for Policy {
    fn read(&mut self, until: u64) -> Option<Snapshot> {
        self.owner.send(Request::Read(until)).ok()?;
        match self.replies.recv().ok()? {
            Answer::Sample(sample) if sample.scope.authorization != Authorization::Denied => {
                Some(*sample)
            }
            _ => None,
        }
    }

    fn send(&mut self, intent: Submit, until: u64) -> Option<()> {
        self.owner.send(Request::Send(intent, until)).ok()?;
        matches!(self.replies.recv().ok()?, Answer::Submitted).then_some(())
    }

    fn delay(&mut self, _: u64) -> Option<()> {
        // The owner handles at most one exchange per dispatch turn.
        Some(())
    }
}

/// The only order in which D18 changed the pair. Read both, take 5G from the
/// SIM without data, read both, give 5G to the SIM with data, read both. A
/// reading owner stops after the first two steps.
pub(super) fn step(target: Slot, ordinal: u8) -> Option<(Slot, Action)> {
    let peer = if target == Slot::One {
        Slot::Two
    } else {
        Slot::One
    };
    Some(match ordinal {
        1 | 4 | 7 => (peer, Action::Get),
        2 | 5 | 8 => (target, Action::Get),
        3 => (peer, Action::LowerToLte),
        6 => (target, Action::AllowNr),
        _ => return None,
    })
}

pub(super) struct Plan {
    replies: Option<Sender<Answer>>,
    actions: Receiver<Request>,
    thread: Option<JoinHandle<()>>,
}

impl Plan {
    pub fn spawn(deadline: u64) -> Option<Self> {
        Self::start(deadline, run_selected)
    }

    pub fn spawn_boot_cap(deadline: u64) -> Option<Self> {
        Self::start(deadline, run_boot_cap)
    }

    pub fn spawn_release(deadline: u64) -> Option<Self> {
        Self::start(deadline, run_release)
    }

    fn start(deadline: u64, execute: fn(&mut Policy, u64) -> Option<Report>) -> Option<Self> {
        let (owner, actions) = channel();
        let (tx, replies) = channel();
        let thread = Builder::new()
            .name("mode-proof".into())
            .spawn(move || {
                let mut policy = Policy { owner, replies };
                let report = execute(&mut policy, deadline);
                let _ = policy.owner.send(Request::End(report));
            })
            .ok()?;
        Some(Self {
            replies: Some(tx),
            actions,
            thread: Some(thread),
        })
    }

    pub fn next(&self) -> Option<Request> {
        match self.actions.try_recv() {
            Ok(msg) => Some(msg),
            Err(TryRecvError::Disconnected) => Some(Request::End(None)),
            Err(TryRecvError::Empty) => None,
        }
    }

    pub fn sample(&self, value: Snapshot) -> bool {
        self.replies
            .as_ref()
            .is_some_and(|tx| tx.send(Answer::Sample(Box::new(value))).is_ok())
    }

    pub fn submitted(&self) -> bool {
        self.replies
            .as_ref()
            .is_some_and(|tx| tx.send(Answer::Submitted).is_ok())
    }
}

impl Drop for Plan {
    fn drop(&mut self) {
        // One request can be outstanding, always awaiting our answer.
        // On owner loss disconnect before joining, even mid-request.
        drop(self.replies.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
