// SPDX-License-Identifier: GPL-2.0-or-later
//! One request at a time for both lines, bound to one card.
use crate::{
    wire::{self, Fault, Request},
    Binding, Change, Rule, Service, Slot, Trouble,
};

/// The stock RIL gives the modem 33 seconds for each request of this group.
pub const WAIT_NS: u64 = 33_000_000_000;
/// A change needs a reading which is not older than this.
pub const CHANGE_FRESH_NS: u64 = 300_000_000_000;
/// After a missing answer the late one must not meet a new question.
const QUIET_NS: u64 = 10_000_000_000;
/// The line can also leave LTE or IMS shortly after its request ended.
const AFTER_NS: u64 = 30_000_000_000;
/// A line which does not come back is not asked again for this long.
pub const HOLD_NS: u64 = 600_000_000_000;

const ACCEPTED: u16 = 0x8000;

/// What the administrator allows. Nothing by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Allowed {
    #[default]
    Nothing,
    Read,
    Change,
}

/// What a request can cost its line: the modem may take it to an old
/// circuit network, which ends LTE and with it the IMS registration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// LTE or 5G.
    pub packet: bool,
    /// Registered for IMS, reported and current.
    pub ims: bool,
}

impl Link {
    fn holds(self, before: Self) -> bool {
        self.packet >= before.packet && self.ims >= before.ims
    }
}

/// The present condition of the lines, sampled for this very request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    pub allowed: Allowed,
    /// The line has a service of its network.
    pub registered: bool,
    /// A call in any phase, on either line.
    pub call: bool,
    pub link: Link,
}

/// What a client may show. `rule` stays while `trouble` explains why the
/// last attempt did not renew it. After a refusal, a lost network or an
/// unconfirmed change there is no rule: the state is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub rule: Option<Rule>,
    pub seen_ns: u64,
    pub trouble: Option<Trouble>,
    pub revision: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    Changing,
    /// The second reading after an accepted change.
    Checking,
}

struct Active {
    owner: Binding,
    service: Service,
    phase: Phase,
    wish: Option<Change>,
    deadline_ns: u64,
    /// The bytes went to the port.
    sent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    pub owner: Binding,
    pub service: Service,
    pub result: Result<(), Trouble>,
}

struct Watch {
    owner: Binding,
    before: Link,
    until_ns: u64,
    lost: bool,
}

/// A change of the link which belongs to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    /// With the request which it ended, if one was still open.
    Lost(Option<Finished>),
    Back,
}

/// What the owner of the port has to do now.
#[derive(PartialEq, Eq)]
pub enum Turn {
    Wait,
    Send(Request),
    Done(Finished),
}

#[derive(Default)]
pub struct Session {
    owners: [Option<Binding>; 2],
    entries: [[Entry; 7]; 2],
    active: Option<Active>,
    quiet_until_ns: u64,
    watch: Option<Watch>,
    revision: u32,
}

impl Session {
    /// The card of a slot. Another card starts with nothing known.
    pub fn follow(&mut self, slot: Slot, owner: Option<Binding>) -> Option<Finished> {
        let owner = owner.filter(|o| o.slot == slot && o.generation != 0);
        let i = slot as usize;
        if self.owners[i] == owner {
            return None;
        }
        self.owners[i] = owner;
        self.entries[i] = Default::default();
        self.watch.take_if(|w| w.owner.slot == slot);
        self.revision = self.revision.wrapping_add(1);
        let gone = self.active.take_if(|a| a.owner.slot == slot)?;
        Some(Finished {
            owner: gone.owner,
            service: gone.service,
            result: Err(Trouble::Withdrawn),
        })
    }

    pub fn entry(&self, owner: Binding, service: Service) -> Option<&Entry> {
        (self.owners[owner.slot as usize] == Some(owner))
            .then(|| &self.entries[owner.slot as usize][service.index()])
    }

    /// Grows with every change of any entry.
    pub fn revision(&self) -> u32 {
        self.revision
    }

    pub fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub fn active(&self) -> Option<(Binding, Service)> {
        self.active.as_ref().map(|a| (a.owner, a.service))
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.deadline_ns)
    }

    fn admit(&self, owner: Binding, now: u64, gate: Gate, need: Allowed) -> Result<(), Trouble> {
        if self.owners[owner.slot as usize] != Some(owner) {
            Err(Trouble::Withdrawn)
        } else if (gate.allowed as u8) < need as u8 {
            Err(Trouble::Disabled)
        } else if gate.call {
            Err(Trouble::Call)
        } else if !gate.registered {
            Err(Trouble::NotRegistered)
        } else if self
            .watch
            .as_ref()
            .is_some_and(|w| w.lost && now < w.until_ns)
        {
            // Both lines share one radio: the other one waits as well.
            Err(Trouble::FellBack)
        } else if self.active.is_some() || now < self.quiet_until_ns {
            Err(Trouble::Busy)
        } else {
            Ok(())
        }
    }

    /// Remember what the line had before its first request. A row of
    /// requests keeps that comparison, or the second would accept the loss
    /// which the first one caused.
    fn watch(&mut self, owner: Binding, link: Link, now: u64) {
        let kept = self
            .watch
            .take()
            .filter(|w| w.owner == owner && !w.lost && now < w.until_ns)
            .map_or(link, |w| w.before);
        self.watch = Some(Watch {
            owner,
            before: Link {
                packet: link.packet | kept.packet,
                ims: link.ims | kept.ims,
            },
            until_ns: now.saturating_add(WAIT_NS + AFTER_NS),
            lost: false,
        });
    }

    /// Compare the line with its condition before the request. A loss ends
    /// an open request at once, without a repetition.
    pub fn observe(&mut self, owner: Binding, link: Link, now: u64) -> Option<Shift> {
        let watch = self.watch.as_mut().filter(|w| w.owner == owner)?;
        if now >= watch.until_ns {
            self.watch = None;
            return None;
        }
        if watch.lost {
            if !link.holds(watch.before) {
                return None;
            }
            self.watch = None;
            return Some(Shift::Back);
        }
        if link.holds(watch.before) {
            return None;
        }
        let open = self.active.as_ref().filter(|a| a.owner == owner);
        if open.is_some_and(|a| !a.sent && a.phase == Phase::Reading) {
            // Nothing has left the phone, so this loss has another cause.
            watch.before = link;
            return None;
        }
        watch.lost = true;
        watch.until_ns = now.saturating_add(HOLD_NS);
        let done = open.map(|a| (a.phase, a.deadline_ns)).map(|(phase, end)| {
            // Its answer can still come and must not meet a new question.
            self.quiet_until_ns = end.saturating_add(QUIET_NS);
            self.end(if phase == Phase::Reading {
                Trouble::FellBack
            } else {
                Trouble::Unconfirmed
            })
        });
        Some(Shift::Lost(done))
    }

    /// Prepare one reading. A refusal here has not reached the modem and
    /// does not touch what is known.
    pub fn read(
        &mut self,
        owner: Binding,
        service: Service,
        now: u64,
        gate: Gate,
    ) -> Result<Request, Trouble> {
        self.admit(owner, now, gate, Allowed::Read)?;
        self.watch(owner, gate.link, now);
        self.active = Some(Active {
            owner,
            service,
            phase: Phase::Reading,
            wish: None,
            deadline_ns: now.saturating_add(WAIT_NS),
            sent: false,
        });
        Ok(Request::read(service))
    }

    /// Prepare one change, only of a rule which the user has seen confirmed.
    pub fn change(
        &mut self,
        owner: Binding,
        wish: Change,
        now: u64,
        gate: Gate,
    ) -> Result<Request, Trouble> {
        if !wish.service.changeable() {
            return Err(Trouble::Invalid);
        }
        self.admit(owner, now, gate, Allowed::Change)?;
        let request = Request::change(&wish).ok_or(Trouble::Invalid)?;
        let entry = &self.entries[owner.slot as usize][wish.service.index()];
        if entry.rule.is_none()
            || entry.trouble.is_some()
            || entry.revision != wish.seen
            || now.saturating_sub(entry.seen_ns) >= CHANGE_FRESH_NS
        {
            return Err(Trouble::Unseen);
        }
        if !wish.cost_accepted {
            return Err(Trouble::Cost);
        }
        self.watch(owner, gate.link, now);
        self.active = Some(Active {
            owner,
            service: wish.service,
            phase: Phase::Changing,
            wish: Some(wish),
            deadline_ns: now.saturating_add(WAIT_NS),
            sent: false,
        });
        Ok(request)
    }

    /// The bytes went out completely.
    pub fn sent(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.sent = true;
        }
    }

    /// The port did not take the bytes. For the second reading the change
    /// has already happened, so it ends as unconfirmed.
    pub fn unsent(&mut self) -> Option<Finished> {
        let phase = self.active.as_ref()?.phase;
        Some(self.end(if phase == Phase::Checking {
            Trouble::Unconfirmed
        } else {
            Trouble::Busy
        }))
    }

    fn note(&mut self, service: Service, slot: Slot, update: impl FnOnce(&mut Entry)) {
        self.revision = self.revision.wrapping_add(1).max(1);
        let entry = &mut self.entries[slot as usize][service.index()];
        update(entry);
        entry.revision = self.revision;
    }

    /// End without a new confirmed state. The previous one stays only if
    /// the network can still be expected to hold it and to answer for it.
    fn end(&mut self, trouble: Trouble) -> Finished {
        let active = self.active.take().expect("an open request");
        self.note(active.service, active.owner.slot, |entry| {
            entry.trouble = Some(trouble);
            if matches!(
                trouble,
                Trouble::Refused(_) | Trouble::FellBack | Trouble::Unconfirmed
            ) {
                entry.rule = None;
            }
        });
        Finished {
            owner: active.owner,
            service: active.service,
            result: Err(trouble),
        }
    }

    /// The modem's verdict on a request of this group: 0x8001 with the
    /// group, the command, the kind and a code.
    pub fn verdict(&mut self, owner: Binding, data: &[u8], now: u64) -> Turn {
        let Some(active) = self.active.as_mut().filter(|a| a.owner == owner && a.sent) else {
            return Turn::Wait;
        };
        let changing = active.phase == Phase::Changing;
        let sub = match active.service {
            Service::Waiting => wire::WAITING,
            Service::Forward(_) => wire::FORWARD,
            Service::HideNumber | Service::CallerId => wire::CALLER,
        };
        let &[wire::MAIN, command, kind, low, high, ..] = data else {
            return Turn::Wait;
        };
        if command != sub || kind != if changing { 3 } else { 2 } {
            return Turn::Wait;
        }
        let code = u16::from_le_bytes([low, high]);
        match (active.phase, code) {
            (Phase::Changing, ACCEPTED) => {
                active.phase = Phase::Checking;
                active.deadline_ns = now.saturating_add(WAIT_NS);
                active.sent = false;
                if let Some(watch) = self.watch.as_mut().filter(|w| !w.lost) {
                    watch.until_ns = now.saturating_add(WAIT_NS + AFTER_NS);
                }
                Turn::Send(Request::read(active.service))
            }
            // The answer itself is still to come.
            (_, ACCEPTED) => Turn::Wait,
            // The change was accepted, only its reading was refused.
            (Phase::Checking, _) => Turn::Done(self.end(Trouble::Unconfirmed)),
            (_, code) => Turn::Done(self.end(Trouble::Refused(code))),
        }
    }

    /// An answer of the modem: command `sub`, type RESP.
    pub fn answer(&mut self, owner: Binding, sub: u8, data: &[u8], now: u64) -> Turn {
        let Some(active) = self.active.as_ref().filter(|a| {
            a.owner == owner
                && a.sent
                && a.phase != Phase::Changing
                && Request::read(a.service).sub == sub
        }) else {
            return Turn::Wait;
        };
        let checking = active.phase == Phase::Checking;
        match wire::answer(active.service, data) {
            Err(Fault::Other) => Turn::Wait,
            Err(Fault::Unclear) if checking => Turn::Done(self.end(Trouble::Unconfirmed)),
            Err(Fault::Unclear) => Turn::Done(self.end(Trouble::Unclear)),
            Ok(rule) => {
                let active = self.active.take().expect("an open request");
                let result = match &active.wish {
                    Some(wish) if !wire::matches(wish, &rule) => Err(Trouble::Different),
                    _ => Ok(()),
                };
                self.note(active.service, active.owner.slot, |entry| {
                    entry.rule = Some(rule);
                    entry.seen_ns = now;
                    entry.trouble = result.err();
                });
                Turn::Done(Finished {
                    owner: active.owner,
                    service: active.service,
                    result,
                })
            }
        }
    }

    /// Never a repetition: a request whose answer is missing may still have
    /// reached the network.
    pub fn tick(&mut self, now: u64) -> Option<Finished> {
        let active = self.active.as_ref().filter(|a| now >= a.deadline_ns)?;
        let trouble = match (active.phase, active.sent) {
            (Phase::Reading, true) => Trouble::NoAnswer,
            (Phase::Reading | Phase::Changing, false) => Trouble::Busy,
            (Phase::Changing, true) | (Phase::Checking, _) => Trouble::Unconfirmed,
        };
        self.quiet_until_ns = now.saturating_add(QUIET_NS);
        Some(self.end(trouble))
    }
}
