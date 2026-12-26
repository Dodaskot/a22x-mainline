//! Current packet proof and link identity. A readable alias alone never
//! means that IMS has registered. Do not retain or print addresses.
use super::{air, Binding, Error, Lines, Result, Slot};
use crate::{
    admission::{service::Preferences, Admission},
    engine::ims_scheduler::interface::{Link, Observation},
    source::{ImsSample, Source},
    transport::Transport,
};
use a22x_ims_line_native::{Network, Radio, Retained, Session};
use a22x_ims_runtime::iface::{Action, Generation};
use dbus::blocking::Connection;

#[path = "ims2_session.rs"]
mod cid6;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Packet {
    owner: Binding,
    generation: Option<Generation>,
    ready: bool,
    act: Option<u8>,
    code: Option<u8>,
    primary_mask: Option<u8>,
    cid6: Option<cid6::State>,
    /// Through the ePDG: the addresses in the tunnel, and nothing of a cell.
    wlan: Option<Session>,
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
            cid6: None,
            wlan: None,
        })
    }

    fn over_wifi(owner: Binding, session: Session) -> Self {
        Self {
            owner,
            generation: None,
            ready: true,
            act: None,
            code: None,
            primary_mask: None,
            cid6: None,
            wlan: Some(session),
        }
    }

    fn closed(self) -> Option<u32> {
        match self.cid6 {
            Some(cid6::State::Closed { configs }) => Some(configs),
            _ => None,
        }
    }

    fn secondary(self, link: Option<Link>) -> Option<Observation> {
        (self.owner.slot == Slot::Two).then_some(())?;
        Some(Observation {
            binding: self.owner,
            generation: self.generation?,
            sim_ready: self.ready,
            ps_act: self.act?,
            ps: self.code?,
            closed: self.closed(),
            losses: match self.cid6 {
                Some(cid6::State::Configured { losses, .. }) => Some(losses),
                _ => None,
            },
            link: link.filter(|_| self.closed().is_none()),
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
    /// The line runs over Wi-Fi: no cell and no choice of one matters.
    pub(super) air: Option<&'a air::Shared>,
}

pub(super) struct Sample {
    packet: Packet,
    radio: Radio,
    link: Option<Link>,
}

impl Check<'_> {
    pub(super) fn read(&self, owner: Binding) -> Result<Sample> {
        if let Some(air) = self.air {
            return Sample::over_wifi(&air.borrow(), owner, self.policy.operational());
        }
        if owner.generation == 0
            || !self.policy.operational()
            || self.prefs.selected != owner.slot
            || !self.prefs.switch_on
            || self.prefs.radio_blocked
        {
            return Err(Error::Rejected);
        }
        let session = || {
            if owner.slot == Slot::Two {
                self.source.nodes.ims2_session().map_err(|_| Error::Stale)
            } else {
                Ok(None)
            }
        };
        let before = session()?;
        let raw = self
            .source
            .ims_sample(self.lines, owner.slot)
            .ok_or(Error::Stale)?;
        let mut packet = Packet::from_sample(owner, &raw)?;
        let mut link = Link::read(owner.slot)?;
        if link.as_ref().is_some_and(|l| l.slot() != owner.slot) {
            return Err(Error::Stale);
        }
        if let Some(generation) = packet.generation {
            packet.cid6 = cid6::observe(
                before.as_deref(),
                session()?.as_deref(),
                generation,
                super::now()?,
                link.as_ref().is_some_and(Link::has_alias),
            )?;
            if packet.closed().is_some() {
                link = None;
            }
        }
        Ok(Sample {
            packet,
            radio: raw.radio,
            link,
        })
    }

    /// For a command which only takes something away from the modem. The card
    /// is still the same one, whatever has become of its network.
    pub(super) fn confirm_card(&self, io: &Transport, owner: Binding) -> Result<()> {
        self.policy
            .verify_writer(self.bus)
            .map_err(|_| Error::Aborted)?;
        io.confirm_line(owner)?;
        if !self.policy.operational() {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn confirm(&self, io: &Transport, owner: Binding) -> Result<Sample> {
        self.policy
            .verify_writer(self.bus)
            .map_err(|_| Error::Aborted)?;
        io.confirm_line(owner)?;
        let current = self.read(owner)?;
        if self.air.is_none() {
            self.prefs
                .confirm(&self.policy.profile)
                .map_err(|_| Error::Stale)?;
        }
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
        let current = self.confirm(io, before.binding)?;
        let now = current.interface().ok_or(Error::Stale)?;
        if !current.follows_release(before, &now, finishing, action) {
            return Err(Error::Stale);
        }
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
    /// The tunnel lives in this process, so its state is always current.
    pub(super) fn over_wifi(air: &air::Air, owner: Binding, operational: bool) -> Result<Self> {
        if owner.generation == 0 || !operational {
            return Err(Error::Rejected);
        }
        let session = air.session().filter(|_| air.owner() == owner);
        let session = session.ok_or(Error::Stale)?;
        Ok(Self {
            packet: Packet::over_wifi(owner, session),
            radio: Radio::Wlan { up: true },
            link: None,
        })
    }

    fn session(&self) -> Option<Session> {
        let link = self.link.as_ref().and_then(Link::session);
        self.packet.wlan.or(link)
    }

    fn follows_release(
        &self,
        before: &Observation,
        now: &Observation,
        finishing: bool,
        action: Action,
    ) -> bool {
        if before.closed == now.closed {
            return true;
        }
        // A newly issued ACT may have received its IP configuration
        // before the independent action receipt is consumed.
        matches!((before.closed, now.closed, self.packet.cid6),
            (Some(old), None, Some(cid6::State::Configured { configs, losses }))
                if finishing && action == Action::Activate && old == losses
                    && old.checked_add(1) == Some(configs)
                    && now.link.as_ref().is_some_and(Link::has_alias))
    }

    pub(super) fn losses(&self) -> Option<u32> {
        match self.packet.cid6 {
            Some(cid6::State::Configured { losses, .. }) => Some(losses),
            _ => None,
        }
    }

    pub(super) fn closed(&self) -> bool {
        self.packet.closed().is_some()
    }

    /// Also reject an old SIP worker if a new configuration was already
    /// published by the time the owner sampled the release.
    pub(super) fn ended(&self, running_losses: Option<u32>) -> bool {
        self.closed() || self.losses() != running_losses
    }

    pub(super) fn released_since(&self, owner: Binding, losses: Option<u32>) -> bool {
        owner.slot == Slot::Two
            && self.owner() == owner
            && self.packet.cid6.is_some_and(|s| s.released_since(losses))
    }

    pub(super) fn ready(&self) -> bool {
        self.packet.ready
    }
    pub(super) fn owner(&self) -> Binding {
        self.packet.owner
    }
    pub(super) fn act(&self) -> Option<u32> {
        // VoLTE and USSI also consume ACT directly. Do not turn a
        // measured PS33 into permission if PrimaryRaw vetoed LTE.
        if self.packet.act == Some(33) && self.packet.primary_mask.is_some_and(|mask| mask & 8 == 0)
        {
            return None;
        }
        self.packet.act.map(u32::from)
    }
    pub(super) fn connected(&self) -> bool {
        !self.closed() && self.session().is_some()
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
        let session = self.session();
        line.observe(self.packet.owner, worker, home, self.radio, session)
    }
}

pub(super) struct Witness {
    packet: Packet,
    link: Option<Link>,
}

impl Witness {
    // A changed renewal hint also warrants a full poll. It remains a hint
    // and is deliberately not part of an action's identity check below.
    pub(super) fn unchanged_for_idle(&self, now: &Sample) -> bool {
        now.ready()
            && now.connected()
            && self.packet == now.packet
            && self.link == now.link
            && self.link.as_ref().map(Link::routed) == now.link.as_ref().map(Link::routed)
    }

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
