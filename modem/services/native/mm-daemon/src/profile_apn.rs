//! Shared read-only APN selection. Admission belongs to MM, and a valid
//! APN is never by itself a permit for a SET, attach or lane change.
use super::{io, profile, Apn, Binding, Context, Lines, Slot, Source, Witness, Work};
use a22x_telephony::subscription::Line;

#[cfg(test)]
#[path = "profile_apn_tests.rs"]
mod tests;

pub(super) struct Selected {
    kind: u8,
    name: Box<str>,
}

impl Selected {
    pub(super) fn from(inputs: profile::Inputs<'_>, home: profile::Home) -> Option<Self> {
        let apn = inputs.indexed(home.as_str())?;
        let (kind, name, user, password) = apn.fields();
        if !user.is_empty() || !password.is_empty() {
            return None;
        }
        Apn::new(kind, name, "", "").ok()?;
        Some(Self {
            kind,
            name: name.into(),
        })
    }

    pub(super) fn apn(&self) -> Option<Apn<'_>> {
        Apn::new(self.kind, &self.name, "", "").ok()
    }

    pub(super) fn confirms(
        inputs: profile::Inputs<'_>,
        home: profile::Home,
        approved: &Apn<'_>,
    ) -> bool {
        Self::from(inputs, home)
            .as_ref()
            .and_then(Self::apn)
            .is_some_and(|current| current.fields() == approved.fields())
    }

    pub(super) fn secondary(
        file: &io::Snapshot<'_>,
        owner: Binding,
        key: io::CardKey,
        home: profile::Home,
        approved: &Apn<'_>,
    ) -> bool {
        owner.slot == Slot::Two
            && owner.generation != 0
            && file.binding == owner
            && file.card == key
            && file.data_enabled
            && matches!(file.lookup, profile::Lookup::Existing(_))
            && Self::confirms(file.inputs, home, approved)
    }
}

/// Keep only the public bindings and radio witnesses for this poll. The
/// transport independently re-reads both cards at the point of use.
#[derive(Clone, Copy)]
pub(super) struct Owners {
    bindings: [Binding; 2],
    lines: Lines,
    current: profile::Observation,
}

impl Owners {
    pub(super) fn observe(ctx: &Context<'_>) -> Option<Self> {
        if !ctx.policy.operational() || !ctx.current_bus() || !ctx.radio_on || !ctx.primary_exposed
        {
            return None;
        }
        let pair = Self::validated(
            Slot::ALL.map(|s| ctx.core.line(s)),
            ctx.lines,
            ctx.source.profile_sample?,
            ctx.source.epoch()?,
        )?;
        // The last MM sample can outlive a physical replacement. Compare
        // both card witnesses again before exposing a HOME to a consumer.
        pair.witnesses(ctx.source)?;
        Some(pair)
    }

    fn validated(
        live: [Line; 2],
        lines: Lines,
        current: profile::Observation,
        run: u64,
    ) -> Option<Self> {
        let bindings = live.map(|line| line.owner);
        for slot in Slot::ALL {
            let b = bindings[slot as usize];
            let line = lines[slot as usize]?;
            if b.slot != slot
                || b.generation == 0
                || !line.status.unlocked()
                || line.unlock != 1
                || line.card != a22x_profile_native::Status::Ready
                || live[slot as usize].state != line.status
            {
                return None;
            }
        }
        let Witness::Primary(first) = lines[0]?.owner else {
            return None;
        };
        let Witness::Secondary(peer) = lines[1]?.owner else {
            return None;
        };
        if first == 0
            || run == 0
            || peer.serial == 0
            || current.key() != peer.card
            || current.key().run_ns != run
        {
            return None;
        }
        Some(Self {
            bindings,
            lines,
            current,
        })
    }

    pub(super) fn observes(self, owner: Binding, second: profile::Observation) -> bool {
        self.bindings[owner.slot as usize] == owner && self.current == second
    }

    pub(super) fn observes_nr(self, owner: Binding, second: profile::Observation) -> bool {
        use a22x_telephony::subscription::LineState::{Home, Roaming};
        owner.slot == Slot::Two
            && self.observes(owner, second)
            && second.sample().standalone_nr()
            && self.lines[1].is_some_and(|line| {
                line.access == a22x_radio_core::access::NR
                    && line.packet == 2
                    && line.packet_code == second.sample().ps().map(|ps| i32::from(ps.code))
                    && matches!(
                        (line.status, line.packet_code, line.registration),
                        (Home, Some(2), 1) | (Roaming, Some(6), 5)
                    )
            })
    }

    pub(super) fn current(self, owner: Binding, source: &Source, work: &mut Work) -> Option<()> {
        if !self.observes(owner, source.profile_sample?) {
            return None;
        }
        let transport = work.io().ok()?;
        transport.ready().ok()?;
        for b in self.bindings {
            transport.confirm_line(b).ok()?;
        }
        self.witnesses(source)
    }

    fn witnesses(self, source: &Source) -> Option<()> {
        let (first, second) = source.mode_witnesses(self.lines)?;
        let Witness::Secondary(peer) = self.lines[1]?.owner else {
            return None;
        };
        (first != 0
            && self.lines[0]?.owner == Witness::Primary(first)
            && second == peer.card
            && source.epoch()? == second.run_ns)
            .then_some(())
    }
}

/// A card whose neighbour is known to be absent, locked or faulty. Its data
/// moves without the other slot. Everything which the pair has to prove of
/// this card is proved here as well.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(super) struct Only;

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Only {
    pub(super) fn current(ctx: &Context<'_>, owner: Binding, work: &mut Work) -> Option<()> {
        if !ctx.policy.operational() || !ctx.current_bus() || !ctx.radio_on {
            return None;
        }
        Self::validated(Slot::ALL.map(|s| ctx.core.line(s)), ctx.lines, owner)?;
        let transport = work.io().ok()?;
        transport.ready().ok()?;
        transport.confirm_line(owner).ok()?;
        ctx.source.only_witness(owner.slot, ctx.lines)
    }

    fn validated(live: [Line; 2], lines: Lines, owner: Binding) -> Option<()> {
        let own = live[owner.slot as usize];
        let line = lines[owner.slot as usize]?;
        (owner.generation != 0
            && own.owner == owner
            && own.state == line.status
            && line.status.unlocked()
            && line.unlock == 1
            && line.card == a22x_profile_native::Status::Ready
            && !live[1 - owner.slot as usize].state.unlocked()
            && lines[1 - owner.slot as usize].is_none_or(|peer| !peer.status.unlocked()))
        .then_some(())
    }
}
