//! SMS over IMS between the one owner of all messages and the registration
//! of a line. Received ones go to the same inbox as those of the modem, and
//! the network hears of them after the inbox has them. A sent part leaves on
//! this path only while the registration offers it, and comes back to the
//! modem only with the proof that it has not left (see a22x_ims_sms::submit).
use super::{Attempt, Binding, Error, Result, Work};
use a22x_ims_runtime::service::dispatch::{
    sms::{
        engine::Event,
        submit::{Act, Line},
    },
    SmsCommand,
};
use a22x_inbox_service::ims_ready::{Ready, Tracker};
use std::collections::VecDeque;

const WAITING: usize = 16;
/// Shorter than the wait of the network, so that no report comes too late.
const STORE_NS: u64 = 50_000_000_000;

/// The worker and the registration which a message belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Scope {
    pub(crate) owner: Binding,
    pub(crate) worker: u64,
    pub(crate) epoch: u64,
}

/// A received message on its way to the disk. Private, hence no Debug.
pub(crate) struct Arrival {
    pub(crate) scope: Scope,
    pub(crate) token: u64,
    /// The payload of an inbox row, in its hexadecimal spelling.
    pub(crate) payload: String,
    pub(crate) until: u64,
}

/// One part which left the modem path. The bytes stay here for a refusal.
pub(super) struct Part {
    pub(super) scope: Scope,
    pub(super) attempt: Attempt,
    pub(super) serial: u64,
    pub(super) centre: Vec<u8>,
    pub(super) tpdu: Vec<u8>,
    pub(super) number: u8,
    pub(super) total: u8,
    pub(super) deadline: u64,
    end: Option<(Act, u8)>,
}

#[derive(Default)]
pub(crate) struct Messages {
    tracker: Tracker,
    /// The registration of each line, with or without the service.
    live: [Option<Scope>; 2],
    ready: [Option<Scope>; 2],
    commands: VecDeque<(Scope, SmsCommand)>,
    pub(super) part: Option<Part>,
}

impl Messages {
    pub(super) fn ready(&self, owner: Binding) -> Option<Scope> {
        self.ready[owner.slot as usize].filter(|s| {
            s.owner == owner && self.tracker.ready(owner) == Ready::Yes && self.part.is_none()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hand_over(
        &mut self,
        scope: Scope,
        attempt: Attempt,
        serial: u64,
        centre: &[u8],
        tpdu: &[u8],
        (number, total): (u8, u8),
        deadline: u64,
    ) {
        self.commands.push_back((
            scope,
            SmsCommand::Submit {
                epoch: scope.epoch,
                serial,
                // The first octet of the modem's form counts the others.
                centre: centre.get(1..).unwrap_or_default().to_vec(),
                tpdu: tpdu.to_vec(),
            },
        ));
        self.part = Some(Part {
            scope,
            attempt,
            serial,
            centre: centre.to_vec(),
            tpdu: tpdu.to_vec(),
            number,
            total,
            deadline,
            end: None,
        });
    }

    /// The end of the part, once. None while the network still has it.
    pub(super) fn ended(&mut self) -> Option<(Part, Act, u8)> {
        let (act, reference) = self.part.as_ref()?.end?;
        self.part.take().map(|p| (p, act, reference))
    }

    /// An order which nobody has taken yet has not left the service.
    fn withdraw(&mut self, over: impl Fn(Scope) -> bool) {
        let unsent = self.commands.iter().any(|(s, c)| {
            over(*s)
                && matches!((c, &self.part), (SmsCommand::Submit { serial, .. }, Some(p)) if *serial == p.serial)
        });
        self.commands.retain(|(s, _)| !over(*s));
        if let Some(part) = self.part.as_mut().filter(|p| over(p.scope)) {
            let act = if unsent {
                Act::FallbackNas
            } else {
                Act::Unknown
            };
            part.end.get_or_insert((act, 0));
        }
    }

    /// `offer` is what the registration told the network, and whether the
    /// registrar kept it. `usable` is the answer of the dispatcher now.
    pub(super) fn line(
        &mut self,
        owner: Binding,
        live: Option<Scope>,
        offer: Option<bool>,
        usable: bool,
    ) {
        let i = owner.slot as usize;
        self.live[i] = live;
        let now = live.filter(|_| offer.is_some());
        if self.ready[i] != now {
            // Another registration: no earlier answer counts for it.
            let _ = self.tracker.network_changed(owner);
            self.ready[i] = now;
        }
        if now.is_some() {
            let _ = self.tracker.event(owner, offer == Some(true));
            let _ = self.tracker.query(owner, usable);
        }
        self.withdraw(|s| s.owner.slot == owner.slot && Some(s) != live);
    }
}

impl Work {
    /// Before each turn of the line. `declared` and `echoed` come from the
    /// registration owner. The answer of the dispatcher is asked here again
    /// and has to agree with them, else nothing is known and the modem sends.
    pub(crate) fn ims_sms_line(
        &mut self,
        owner: Binding,
        worker: Option<u64>,
        enabled: bool,
        declared: bool,
        echoed: bool,
    ) {
        let line = Line {
            profile_enabled: enabled,
            registered_smsip: echoed,
        };
        let live = worker.and_then(|worker| {
            self.ims.sms_line(owner, worker, declared, line).ok()?;
            Some(Scope {
                owner,
                worker,
                epoch: self.ims.registration_epoch(owner)?,
            })
        });
        let offer = (enabled && declared).then_some(echoed);
        let usable = live.is_some() && self.ims.sms_ready(owner);
        self.messages.line(owner, live, offer, usable);
    }

    /// Whether messages of this line go over IMS now. None: this registration
    /// does not offer it. Some(None): the sources of the answer disagree.
    pub(crate) fn ims_sms_path(&self, owner: Binding) -> Option<Option<bool>> {
        let i = owner.slot as usize;
        self.messages.ready[i].filter(|s| s.owner == owner)?;
        Some(match self.messages.tracker.ready(owner) {
            Ready::Yes => Some(true),
            Ready::No => Some(false),
            Ready::Conflict | Ready::Unknown => None,
        })
    }

    /// The next order for exactly this worker.
    pub(crate) fn ims_sms_command(&mut self, owner: Binding, worker: u64) -> Option<SmsCommand> {
        let at = self
            .messages
            .commands
            .iter()
            .position(|(s, _)| s.owner == owner && s.worker == worker)?;
        self.messages.commands.remove(at).map(|(_, c)| c)
    }

    pub(crate) fn ims_sms_event(
        &mut self,
        owner: Binding,
        worker: u64,
        event: Event,
        now: u64,
    ) -> Result<()> {
        match event {
            Event::Settled {
                serial,
                act,
                reference,
            } => {
                if let Some(part) = self.messages.part.as_mut().filter(|p| {
                    p.serial == serial && p.scope.owner == owner && p.scope.worker == worker
                }) {
                    part.end.get_or_insert((act, reference));
                }
            }
            Event::Arrived { token, frame } => {
                let scope = self.messages.live[owner.slot as usize]
                    .filter(|s| s.owner == owner && s.worker == worker)
                    .ok_or(Error::Stale)?;
                let Some(rx) = &mut self.incoming else {
                    return Err(Error::Unsupported);
                };
                if rx.ims.len() < WAITING {
                    rx.ims.push_back(Arrival {
                        scope,
                        token,
                        payload: a22x_ims_access::sip::body::hex(&frame),
                        until: now.saturating_add(STORE_NS),
                    });
                }
            }
        }
        Ok(())
    }

    /// What the inbox has done since the last turn.
    pub(crate) fn ims_sms_stored(&mut self) {
        let Some(rx) = &mut self.incoming else { return };
        for (scope, token, saved) in rx.ims_done.drain(..) {
            self.messages
                .commands
                .push_back((scope, SmsCommand::Stored { token, saved }));
        }
    }

    /// The inbox is there and has not failed: only then may the network be
    /// told that messages can be received here.
    pub(crate) fn ims_sms_open(&self) -> bool {
        self.incoming.as_ref().is_some_and(|rx| !rx.faulted())
    }

    /// The state of a line as a turn of its registration would leave it.
    #[cfg(test)]
    pub(crate) fn ims_sms_fixture(&mut self, owner: Binding, offer: Option<bool>, usable: bool) {
        let scope = Scope {
            owner,
            worker: 1,
            epoch: 1,
        };
        self.messages.line(owner, Some(scope), offer, usable);
    }

    pub(super) fn ims_sms_interrupt(&mut self, owner: Binding) {
        self.messages.live[owner.slot as usize] = None;
        self.messages.ready[owner.slot as usize] = None;
        self.messages.withdraw(|s| s.owner == owner);
        if let Some(rx) = &mut self.incoming {
            rx.ims.retain(|a| a.scope.owner != owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_ims_runtime::Slot;

    fn scope(slot: Slot, epoch: u64) -> Scope {
        Scope {
            owner: Binding {
                slot,
                generation: 1,
            },
            worker: 3,
            epoch,
        }
    }

    #[test]
    fn a_line_is_ready_only_while_both_sources_agree_on_this_registration() {
        for slot in Slot::ALL {
            let (mut m, s) = (Messages::default(), scope(slot, 7));
            let other = scope(Slot::ALL[1 - slot as usize], 7);
            let state = |m: &Messages| m.ready(s.owner);
            // Mobile data alone, or a registration without SMS.
            m.line(s.owner, None, Some(true), true);
            assert_eq!(state(&m), None);
            m.line(s.owner, Some(s), None, true);
            assert_eq!(state(&m), None);
            m.line(s.owner, Some(s), Some(false), false);
            assert_eq!(m.tracker.ready(s.owner), Ready::No);
            assert_eq!(state(&m), None);
            // Offered, but the direct question says no: not known.
            m.line(s.owner, Some(s), Some(true), false);
            assert_eq!(
                (state(&m), m.tracker.ready(s.owner)),
                (None, Ready::Conflict)
            );
            m.line(s.owner, Some(s), Some(true), true);
            assert_eq!(state(&m), Some(s));
            // Nothing of the other SIM changes it, and the reverse.
            m.line(other.owner, None, None, false);
            assert_eq!((state(&m), m.ready(other.owner)), (Some(s), None));
            // The service ends, and a new registration is asked anew.
            m.line(s.owner, None, None, false);
            assert_eq!(
                (state(&m), m.tracker.ready(s.owner)),
                (None, Ready::Unknown)
            );
            let next = Scope { epoch: 8, ..s };
            m.line(s.owner, Some(next), Some(true), false);
            assert_eq!(state(&m), None);
            m.line(s.owner, Some(next), Some(true), true);
            assert_eq!(state(&m), Some(next));
            let card = Binding {
                generation: 2,
                ..s.owner
            };
            assert_eq!(m.ready(card), None);
        }
    }
}
