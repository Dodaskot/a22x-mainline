//! Same-turn evidence for a request to return from SIM2 to SIM1. A blank
//! template may use a checked Internet profile on this activation only.
//! The saved template and the initial attach policy stay untouched.
use super::{files, Controller, Operation, Slot, Work};
use crate::{source::Source, transport::Template};

pub(super) struct PrimarySwitch {
    op: Operation,
    from: files::Lane,
    template: Template,
    pub(super) profile: Option<files::ReturnProfile>,
}

impl PrimarySwitch {
    fn accepts(op: Operation, from: files::Lane, view: files::Snapshot) -> bool {
        op.binding.slot == Slot::One
            && op.binding.generation != 0
            && op.serial != 0
            && from.slot == Slot::Two
            && from.want == 0
            && view.lane == Some(from)
            && view.explicit == Some(Slot::One)
            && view.selected == Some(Slot::One)
            && view.mobile_enabled
            && view.radio_on
    }

    fn observe(
        op: Operation,
        from: files::Lane,
        view: files::Snapshot,
        template: Template,
        selected: &files::Apn<'_>,
        only: bool,
    ) -> Option<Self> {
        if !Self::accepts(op, from, view) || template.owner != op.binding {
            return None;
        }
        let profile = if only && template.control.network_default() {
            // The command with a name takes the witnesses of two cards. The
            // plain one brings SIM1 back as it starts alone after a boot.
            // `access_turn` gives it the access point then, as it does there.
            None
        } else if template.control.network_default() {
            Some(files::ReturnProfile::from_selection(selected)?)
        } else if template.control.matches_apn(selected) {
            None
        } else {
            return None;
        };
        Some(Self {
            op,
            from,
            template,
            profile,
        })
    }

    fn confirmed(self, mut fresh: Self) -> Option<Self> {
        if self.op != fresh.op || self.from != fresh.from || self.profile != fresh.profile {
            return None;
        }
        fresh.template = self.template.confirm(fresh.template).ok()?;
        Some(fresh)
    }

    #[cfg(test)]
    fn confirms(self, fresh: Self) -> bool {
        self.confirmed(fresh).is_some()
    }
}

impl Controller {
    pub(super) fn check_primary_switch(
        &mut self,
        op: Operation,
        from: files::Lane,
        source: &Source,
        work: &mut Work,
    ) -> Option<PrimarySwitch> {
        let view = self.sample?;
        if !PrimarySwitch::accepts(op, from, view) {
            return None;
        }
        let only = self.alone(op.binding);
        self.read_primary_template(op.binding, source, work, Some(op), |template, selected| {
            PrimarySwitch::observe(op, from, view, template, selected, only)
        })
    }

    pub(super) fn recheck_primary_switch(
        &mut self,
        original: PrimarySwitch,
        op: Operation,
        from: files::Lane,
        source: &Source,
        work: &mut Work,
    ) -> Option<PrimarySwitch> {
        if !self.idle_except(Some(op)) {
            return None;
        }
        // Files::apply needs the exact data-files sample held immediately
        // before reserve. It takes its own fresh sample at handoff.
        let view = self.sample?;
        let fresh = work.io().ok()?.apn_control(op.binding).ok()?;
        let only = self.alone(op.binding);
        let selected = self.profile_apn(op.binding, source, work)?;
        let second = PrimarySwitch::observe(op, from, view, fresh, &selected, only)?;
        original.confirmed(second)
    }
}

#[cfg(test)]
#[path = "primary_switch_tests.rs"]
mod tests;
