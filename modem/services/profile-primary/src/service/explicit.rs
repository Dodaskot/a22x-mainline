//! A manual choice can request a primary Set only. The scheduler, policy
//! revision, cooldown and uncertain-operation barrier are shared with auto.
use super::{
    Apn, Binding, Clocks, Completion, Control, Error, Inputs, Owner, Permit, Prepared, Recheck,
    Service, Slot, Snapshot, Ticket, Update, Wanted,
};
use std::sync::Weak;

/// The file fields come from Files::explicit_policy. The other three
/// fields come from the same verified template as Recheck::control.
#[derive(Clone, Copy)]
pub struct Explicit<'a> {
    pub policy: (u8, &'a str, &'a Weak<()>),
    pub owner: Binding,
    pub run_ns: u64,
    pub revision: u32,
}

impl Explicit<'_> {
    pub(super) fn prepare(
        self,
        owner: Owner,
        inputs: Inputs<'_>,
        s: Snapshot,
        control: Control,
    ) -> Option<Prepared> {
        let (kind, name, revision) = self.policy;
        if self.owner != owner.binding
            || self.owner.slot != Slot::One
            || matches!(self.owner.generation, 0 | u64::MAX)
            || self.run_ns != owner.run_ns
            || matches!(self.run_ns, 0 | u64::MAX)
            || matches!(owner.card_event, 0 | u32::MAX)
            || !s.idle.allows()
            || !inputs.override_exists
            || !inputs.initial.confirms(Some(revision))
            || !control.explicit_set(self.revision)
            || !crate::evidence::set_name(name)
            || Apn::new(kind, name, "", "").is_err()
        {
            return None;
        }
        Some(Prepared {
            wanted: Wanted {
                kind,
                name: name.into(),
                reopen: s.session,
            },
            body: None,
            control,
            revision: Some(revision.clone()),
            explicit: true,
        })
    }
}

impl Service {
    /// Complete a Build using a freshly validated manual input. Malformed or
    /// unavailable evidence cannot fall through to automatic selection.
    pub fn build_explicit(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        s: Snapshot,
        check: Recheck<'_>,
        explicit: Explicit<'_>,
    ) -> Result<Update, Error> {
        self.complete_with(
            ticket,
            clocks,
            Completion::Build {
                inputs: check.inputs,
                control: Some(check.control),
            },
            s,
            Some(explicit),
        )
    }

    /// Re-read both sources first. The owner must independently approve the
    /// exact Set and possible session loss, even with reopen=false. Approval
    /// checks only the existing grant and must not perform the effect.
    pub fn authorize_explicit(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        s: Snapshot,
        check: Recheck<'_>,
        explicit: Explicit<'_>,
        approve: impl FnOnce(Ticket, u32, &Apn<'_>, bool) -> bool,
    ) -> Result<Permit<'_>, Error> {
        self.authorize_with(ticket, clocks, s, check, Some(explicit), approve)
    }
}
