//! Same-turn evidence for a request to return from SIM2 to SIM1. The lane
//! command itself carries no SIM1 APN. Never replace the template here.
use super::{files, Controller, Operation, Slot, Work};
use crate::{source::Source, transport::Template};

pub(super) struct PrimarySwitch {
    op: Operation,
    from: files::Lane,
    template: Template,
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
    ) -> Option<Self> {
        (Self::accepts(op, from, view)
            && template.owner == op.binding
            && (template.control.matches_apn(selected) || template.control.network_default()))
        .then_some(Self { op, from, template })
    }

    fn confirms(self, fresh: Self) -> bool {
        self.op == fresh.op
            && self.from == fresh.from
            && self.template.confirm(fresh.template).is_ok()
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
        self.read_primary_template(op.binding, source, work, Some(op), |template, selected| {
            PrimarySwitch::observe(op, from, view, template, selected)
        })
    }

    pub(super) fn recheck_primary_switch(
        &mut self,
        original: PrimarySwitch,
        op: Operation,
        from: files::Lane,
        source: &Source,
        work: &mut Work,
    ) -> Option<()> {
        if !self.idle_except(Some(op)) {
            return None;
        }
        // Files::apply needs the exact data-files sample held immediately
        // before reserve. It takes its own fresh sample at handoff.
        let view = self.sample?;
        let fresh = work.io().ok()?.apn_control(op.binding).ok()?;
        let selected = self.profile_apn(op.binding, source, work)?;
        let second = PrimarySwitch::observe(op, from, view, fresh, &selected)?;
        original.confirms(second).then_some(())
    }
}

#[cfg(test)]
#[path = "primary_switch_tests.rs"]
mod tests;
