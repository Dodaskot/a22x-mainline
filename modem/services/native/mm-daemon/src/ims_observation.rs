//! Current packet proof and link identity. A readable alias alone never
//! means that IMS has registered. Do not retain or print addresses.
use super::{Binding, Error, Lines, Result, Slot};
use crate::{
    admission::{service::Preferences, Admission},
    engine::ims_scheduler::interface::{Link, Observation},
    source::{ImsSample, Source},
    transport::Transport,
};
use a22x_ims_line_native::{Network, Radio, Retained};
use a22x_ims_runtime::iface::{Action, Generation};
use dbus::blocking::Connection;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Packet {
    owner: Binding,
    generation: Option<Generation>,
    ready: bool,
    act: Option<u8>,
    code: Option<u8>,
    primary_mask: Option<u8>,
}

impl Packet {
    fn from_sample(owner: Binding, sample: &ImsSample) -> Result<Self> {
        let primary_mask = match (owner.slot, &sample.radio) {
            (
                Slot::One,
                Radio::PrimaryRaw {
                    registered, act, ..
                },
            ) if sample.generation.is_none()
                && sample.act.is_none_or(|v| v == *act)
                && registered & !12 == 0 =>
            {
                Some(*registered)
            }
            (Slot::Two, Radio::Secondary { card, sample: raw }) if *card == raw.key() => {
                let expected = Generation {
                    run_ns: card.run_ns,
                    epoch: card.epoch,
                    card_event: card.card_event,
                };
                let ps = raw.ps().filter(|v| v.event > card.card_event);
                if sample.generation != Some(expected)
                    || sample.act != ps.map(|v| v.act)
                    || sample.ps != ps.map(|v| v.code)
                {
                    return Err(Error::Stale);
                }
                None
            }
            _ => return Err(Error::Stale),
        };
        Ok(Self {
            owner,
            generation: sample.generation,
            ready: sample.ready,
            act: sample.act,
            code: sample.ps,
            primary_mask,
        })
    }

    fn secondary(self, link: Option<Link>) -> Option<Observation> {
        (self.owner.slot == Slot::Two).then_some(())?;
        Some(Observation {
            binding: self.owner,
            generation: self.generation?,
            sim_ready: self.ready,
            ps_act: self.act?,
            ps: self.code?,
            link,
        })
    }
}

/// All references point to one invocation of the selected MM owner.
pub(super) struct Check<'a> {
    pub(super) policy: &'a Admission,
    pub(super) bus: &'a Connection,
    pub(super) source: &'a Source,
    pub(super) lines: Lines,
    pub(super) prefs: Preferences,
}

pub(super) struct Sample {
    packet: Packet,
    radio: Radio,
    link: Option<Link>,
}

impl Check<'_> {
    pub(super) fn read(&self, owner: Binding) -> Result<Sample> {
        if owner.generation == 0
            || !self.policy.operational()
            || self.prefs.selected != owner.slot
            || !self.prefs.switch_on
            || self.prefs.radio_blocked
        {
            return Err(Error::Rejected);
        }
        let raw = self
            .source
            .ims_sample(self.lines, owner.slot)
            .ok_or(Error::Stale)?;
        let packet = Packet::from_sample(owner, &raw)?;
        let link = Link::read(owner.slot)?;
        if link.as_ref().is_some_and(|l| l.slot() != owner.slot) {
            return Err(Error::Stale);
        }
        Ok(Sample {
            packet,
            radio: raw.radio,
            link,
        })
    }

    fn confirm(&self, io: &Transport, owner: Binding) -> Result<Sample> {
        self.policy
            .verify_writer(self.bus)
            .map_err(|_| Error::Aborted)?;
        io.confirm_line(owner)?;
        let current = self.read(owner)?;
        self.prefs
            .confirm(&self.policy.profile)
            .map_err(|_| Error::Stale)?;
        if !current.packet.ready || !self.policy.operational() {
            return Err(Error::Stale);
        }
        Ok(current)
    }

    pub(super) fn confirm_interface(
        &self,
        io: &Transport,
        before: &Observation,
        finishing: bool,
        action: Action,
    ) -> Result<()> {
        let now = self
            .confirm(io, before.binding)?
            .interface()
            .ok_or(Error::Stale)?;
        if interface_allowed(before, &now, finishing, action) {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }
}

fn interface_allowed(
    before: &Observation,
    now: &Observation,
    finishing: bool,
    action: Action,
) -> bool {
    match action {
        Action::Configure => same_interface(before, now, finishing),
        Action::Define | Action::Activate => {
            before.ps == now.ps
                && before.link.as_ref().is_none_or(|link| !link.has_alias())
                && now.continues(before, action)
                && (finishing || before == now)
        }
    }
}

/// Only a successful configuration may have gained an address. The caller
/// still requires a positive exit and a fresh session before accepting it.
fn same_interface(before: &Observation, now: &Observation, finishing: bool) -> bool {
    before.binding.slot == Slot::Two
        && before.binding == now.binding
        && before.generation == now.generation
        && before.sim_ready
        && now.sim_ready
        && before.ps_act == 33
        && now.ps_act == 33
        && matches!(before.ps, 2 | 6)
        && before.ps == now.ps
        && match (&before.link, &now.link) {
            (Some(old), Some(new)) if old.slot() == Slot::Two && finishing => {
                old.same_owner(new)
                    && (old == new || old.session().is_none() && new.session().is_some())
            }
            (Some(old), Some(new)) => old.slot() == Slot::Two && old == new,
            _ => false,
        }
}

impl Sample {
    pub(super) fn ready(&self) -> bool {
        self.packet.ready
    }
    pub(super) fn owner(&self) -> Binding {
        self.packet.owner
    }
    pub(super) fn act(&self) -> Option<u32> {
        self.packet.act.map(u32::from)
    }
    pub(super) fn connected(&self) -> bool {
        self.link.as_ref().and_then(Link::session).is_some()
    }
    pub(super) fn interface(&self) -> Option<Observation> {
        self.packet.secondary(self.link.clone())
    }
    pub(super) fn primary_link(&self) -> Option<&Link> {
        self.link
            .as_ref()
            .filter(|l| self.packet.owner.slot == Slot::One && l.slot() == Slot::One)
    }
    pub(super) fn witness(&self) -> Witness {
        Witness {
            packet: self.packet,
            link: self.link.clone(),
        }
    }
    pub(super) fn network(self, line: &mut Retained, worker: u64, home: &str) -> Result<Network> {
        line.observe(
            self.packet.owner,
            worker,
            home,
            self.radio,
            self.link.as_ref().and_then(Link::session),
        )
    }
}

pub(super) struct Witness {
    packet: Packet,
    link: Option<Link>,
}

impl Witness {
    pub(super) fn confirm(&self, check: &Check<'_>, io: &Transport, b: Binding) -> Result<()> {
        if self.packet.owner != b {
            return Err(Error::Stale);
        }
        let now = check.confirm(io, b)?;
        if self.packet != now.packet || self.link != now.link {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "ims_observation_tests.rs"]
mod tests;
