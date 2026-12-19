//! Shared IMS audio negotiation and synchronous group callbacks.
//!
//! The service owns the clock, entropy, private SIP path and media executor.
//! Pass a [Group] to the two group callbacks of [Ports]. Keep it alive for
//! the whole dialog, including final cleanup. [Local] binds those callbacks
//! to [Events] with one owner reservation per packet or media plan.
//! Use [Local::attach] to derive the group epoch directly from the owner.
//! With a custom [Port], supply its registration epoch to the constructor.
//! After a group step, inspect [Group::fault] and [Group::blocked] before
//! replacing the group. The final call-list callback returns no value.
//! No threads, I/O, implicit retries or mutable global state live here.
#![forbid(unsafe_code)]

pub use a22x_ims_dispatch as dispatch;
pub use dispatch::{cp, group, multi, Binding, Error, Ports};
pub use group::{Completion, Fault, Port, Route, Ticket};

mod audio;
mod local;
pub use audio::{Audio, Mode};
pub use local::{Action, Events, Failure, Key, Local, Receipt, Scope};

struct Pending<'a> {
    path: multi::Config,
    profile: &'a cp::Profile,
    port: &'a mut dyn Port,
}

/// One handoff for a registration epoch and a single dialog. A second
/// dialog needs a new Group, preserving the dispatcher's leg serial.
pub struct Group<'a> {
    scope: Scope,
    pending: Option<Pending<'a>>,
    control: Option<group::PlanControl<'a>>,
}

impl<'a> Group<'a> {
    pub fn new(
        binding: Binding,
        epoch: u64,
        dialog: u64,
        path: multi::Config,
        profile: &'a cp::Profile,
        port: &'a mut dyn Port,
    ) -> Result<Self, Error> {
        if dialog == 0 || port.owner() != (binding, dialog) {
            return Err(Error::Stale);
        }
        let mut group = Self::pending(binding, epoch, path, profile, port)?;
        group.scope.dialog = dialog;
        Ok(group)
    }

    /// Prepare a slot before the dispatcher assigns its voice dialog.
    /// The port must advertise that dialog by the time group_config runs.
    pub fn pending(
        binding: Binding,
        epoch: u64,
        path: multi::Config,
        profile: &'a cp::Profile,
        port: &'a mut dyn Port,
    ) -> Result<Self, Error> {
        if binding.generation == 0 || epoch == 0 || port.owner().0 != binding {
            return Err(Error::Stale);
        }
        let field = |s: &str| !s.is_empty() && s.len() <= 8192 && !s.contains(['\r', '\n', '\0']);
        if path.pc == 0 || !field(&path.contact) || !field(&path.server) || !audio::unicast(path.me)
        {
            return Err(Error::InvalidArgs);
        }
        // Profile keeps its binding private. Ask an isolated, pure CP state
        // to validate the plan's binding before accepting any ownership.
        // No intent from this check is handed to the executor.
        let _ = cp::State::new(binding)
            .prepare(binding, 1, 0, cp::incoming_prepare(profile, path.me, true))
            .map_err(|_| Error::Stale)?;
        Ok(Self {
            scope: Scope {
                binding,
                epoch,
                dialog: 0,
            },
            pending: Some(Pending {
                path,
                profile,
                port,
            }),
            control: None,
        })
    }

    /// The last CP failure includes the owner's serial, even if the
    /// callback (e.g. final call-list cleanup) has no return value.
    pub fn fault(&self) -> Option<Fault> {
        self.control.as_ref().and_then(group::PlanControl::fault)
    }

    pub fn blocked(&self) -> bool {
        self.control
            .as_ref()
            .is_some_and(group::PlanControl::blocked)
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn group_config(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        last_serial: u64,
    ) -> Result<group::Config, Error> {
        if self.scope.binding != binding
            || self.scope.epoch != epoch
            || dialog == 0
            || (self.scope.dialog != 0 && self.scope.dialog != dialog)
        {
            return Err(Error::Stale);
        }
        let pending = self.pending.as_ref().ok_or(Error::InProgress)?;
        if pending.port.owner() != (binding, dialog) {
            return Err(Error::Stale);
        }
        last_serial.checked_add(1).ok_or(Error::TooMany)?;
        let Pending {
            path,
            profile,
            port,
        } = self.pending.take().ok_or(Error::InProgress)?;
        self.control = Some(group::PlanControl::new(
            binding, dialog, path.me, profile, port,
        )?);
        self.scope.dialog = dialog;
        Ok(group::Config { path, last_serial })
    }

    pub fn group(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
    ) -> Option<&mut dyn multi::Control> {
        if self.scope
            != (Scope {
                binding,
                epoch,
                dialog,
            })
        {
            return None;
        }
        Some(self.control.as_mut()?)
    }
}

impl Ports for Group<'_> {
    fn group_config(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        last_serial: u64,
    ) -> Result<group::Config, Error> {
        Group::group_config(self, binding, epoch, dialog, last_serial)
    }

    fn group(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
    ) -> Option<&mut dyn multi::Control> {
        Group::group(self, binding, epoch, dialog)
    }
}
