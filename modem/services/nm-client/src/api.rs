use crate::{
    codec::{self, Text},
    need,
    policy::{self, nm, IFACE, PORTS},
    walk::Work,
    Error, Operation, Outcome, Slot,
};
use std::sync::{Arc, Weak};

/// One read operation. The MM owner supplies a coherent operation serial
/// and generation. A retained request can have multiple read stages.
pub enum Query<'a> {
    Owner,
    Wwan,
    Choice,
    Peer(Slot),
    Preparing,
    Recheck(&'a Pin),
    Recovery {
        per_sim: bool,
        previous_profile: Option<&'a str>,
    },
    Reconnect(policy::Target<'a>),
    /// The binding must refer to the old slot whose activation is still busy.
    Disconnect,
}

/// Why an idle device with its automatic connection off may be activated.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grant {
    None,
    /// The first activation after a watched and stored choice of this SIM.
    Selected,
    /// The caller itself caused the latch with its refusal of a Connect.
    Refused,
}

pub(crate) enum Goal {
    Owner,
    Wwan,
    Choice,
    Peer(Slot),
    Preparing,
    Recheck(Pin),
    Recovery {
        per_sim: bool,
        previous: Option<Text>,
    },
    Target {
        slot: Slot,
        port: &'static str,
        path: Option<Text>,
        disconnect: bool,
    },
}

impl Query<'_> {
    pub(crate) fn goal(self, op: Operation, epoch: &Arc<()>) -> Result<Goal, Error> {
        let slot = op.binding.slot;
        let path = |v: &str| {
            if v.len() <= 1024 && codec::valid_path(v, "Settings") {
                Ok(Text::from(v))
            } else {
                Err(Error::InvalidArgs)
            }
        };
        Ok(match self {
            Self::Owner => Goal::Owner,
            Self::Wwan => Goal::Wwan,
            Self::Choice => Goal::Choice,
            Self::Peer(peer) => Goal::Peer(peer),
            Self::Preparing if slot == Slot::Two => Goal::Preparing,
            Self::Recheck(pin) => {
                if pin.op != op || !Arc::ptr_eq(epoch, &pin.epoch) {
                    return Err(Error::Stale);
                }
                Goal::Recheck(pin.clone())
            }
            Self::Recovery {
                per_sim,
                previous_profile,
            } if slot == Slot::One => Goal::Recovery {
                per_sim,
                previous: previous_profile.map(path).transpose()?,
            },
            Self::Reconnect(target) => {
                if target.interface != IFACE && target.interface != PORTS[slot as usize] {
                    return Err(Error::InvalidArgs);
                }
                Goal::Target {
                    slot,
                    port: target.interface,
                    path: target.path.map(path).transpose()?,
                    disconnect: false,
                }
            }
            Self::Disconnect => Goal::Target {
                slot,
                port: PORTS[slot as usize],
                path: None,
                disconnect: true,
            },
            _ => return Err(Error::InvalidArgs),
        })
    }
}

/// A verified SIM2 PREPARE link. Only the same operation on this owner
/// generation can use its final directed reads.
#[derive(Clone)]
pub struct Pin {
    pub(crate) op: Operation,
    pub(crate) epoch: Arc<()>,
    pub(crate) owner: Text,
    pub(crate) device: Text,
    pub(crate) profile: Text,
    pub(crate) active: Text,
}

pub(crate) struct Scope {
    pub op: Operation,
    pub mm: Text,
    pub owner: Text,
    pub epoch: Arc<()>,
    // A read already returned to MM can still be parked for a fresh local
    // sample. Only the originating client can keep this observation live.
    pub recovery: Option<Weak<()>>,
    pub sequence: u64,
    pub deadline: u64,
}

impl Scope {
    pub(crate) fn current_recovery(&self) -> bool {
        self.recovery
            .as_ref()
            .is_some_and(|pin| pin.strong_count() != 0)
    }
}

pub(crate) enum Action {
    Activate { path: Text, device: Text },
    Deactivate(crate::walk::Release),
    Disconnect { device: Text },
}

/// One-use directed action created only after verification. No generic
/// method dispatch and no method that writes a profile are exposed.
pub struct Intent {
    pub(crate) scope: Scope,
    pub(crate) action: Action,
}

impl Intent {
    pub fn operation(&self) -> Operation {
        self.scope.op
    }
    pub fn deadline_ns(&self) -> u64 {
        self.scope.deadline
    }
}

/// Complete NM projection. The owner must use it during the completion
/// callback with fresh MM evidence and invalidate work on owner changes.
pub struct Snapshot {
    pub(crate) scope: Scope,
    pub(crate) work: Box<Work>,
}

/// One verified busy old device. This is observation only, consumed by
/// the immediately following survey on the same MM and NM acquisition.
pub struct PeerLink {
    scope: Scope,
    device: Text,
    active: Text,
    state: u32,
}

impl Snapshot {
    pub fn operation(&self) -> Operation {
        self.scope.op
    }
    pub fn owner(&self) -> &str {
        &self.scope.owner
    }
    pub fn profile_path(&self) -> Option<&str> {
        self.work.first.profile.as_ref().map(|p| p.path.as_ref())
    }

    /// Return the unambiguous recovery profile, its version and whether
    /// the device is active. The caller still consumes the snapshot through
    /// recovery() for full policy checks. This read creates no capability.
    pub fn single_recovery_profile(&self) -> Option<(&str, u64, bool)> {
        if !self.scope.current_recovery() {
            return None;
        }
        let Goal::Recovery { per_sim, .. } = self.work.goal else {
            return None;
        };
        let first = &self.work.first;
        let second = self.work.second.as_ref()?;
        let path = self.profile_path()?;
        let version = self.work.end.version;
        let active = first.active().ok()?;
        if version == 0 || second.active().ok()? != active {
            return None;
        }
        for walk in [first, second] {
            let profile = walk.profile().ok()?;
            if profile.path.as_ref() != path
                || profile.version != version
                || profile.rechecked != Some(version)
                || !walk.single_available(path)
            {
                return None;
            }
        }
        let [last] = self.work.end.device.paths("AvailableConnections").ok()? else {
            return None;
        };
        if last.as_ref() != path {
            return None;
        }
        if active == "/" {
            self.work.inactive(per_sim).ok()?;
        }
        Some((path, version, active != "/"))
    }

    pub fn wwan_enabled(&self) -> Result<bool, Error> {
        self.work.first.root.flag("WwanEnabled")
    }

    pub fn peer_idle(&self) -> Result<bool, Error> {
        let Goal::Peer(peer) = self.work.goal else {
            return Err(Error::WrongState);
        };
        Ok(self
            .work
            .first
            .with_devices(|root, devices| nm::peer_idle(peer, root, devices)))
    }

    pub fn old_peer(self) -> Result<PeerLink, Error> {
        let Goal::Peer(slot) = self.work.goal else {
            return Err(Error::WrongState);
        };
        need(self.scope.op.binding.slot == slot)?;
        let (device, active, state) = self.work.first.busy_peer(slot)?;
        Ok(PeerLink {
            scope: self.scope,
            device: device.into(),
            active: active.into(),
            state,
        })
    }

    pub fn disconnect_peer(
        mut self,
        prior: PeerLink,
        modem: nm::Modem<'_>,
        now_ns: u64,
    ) -> Result<Intent, Error> {
        let Goal::Target {
            slot,
            disconnect: true,
            ..
        } = self.work.goal
        else {
            return Err(Error::WrongState);
        };
        self.scope.deadline = self.scope.deadline.min(prior.scope.deadline);
        if now_ns >= self.scope.deadline
            || prior.scope.op != self.scope.op
            || slot != self.scope.op.binding.slot
            || prior.scope.mm != self.scope.mm
            || prior.scope.owner != self.scope.owner
            || !Arc::ptr_eq(&prior.scope.epoch, &self.scope.epoch)
            || prior.scope.sequence.checked_add(1) != Some(self.scope.sequence)
        {
            return Err(Error::Stale);
        }
        let expected = (prior.device.as_ref(), prior.active.as_ref(), prior.state);
        let action = self
            .work
            .target(modem, false, Some(expected), Grant::None)?;
        Ok(Intent {
            scope: self.scope,
            action,
        })
    }

    pub fn with_choice<T>(
        &self,
        f: impl FnOnce(policy::Choice<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.work.with_choice(self.owner(), f)
    }

    pub fn complete_settings(
        &self,
        state: &mut policy::Settings,
        now_ns: u64,
        file: policy::Setting<'_>,
    ) -> Result<Option<policy::Store>, Error> {
        let owner = self.owner();
        self.work.with_profiles(|rows| {
            state.complete_profiles(self.scope.op, now_ns, file, owner, rows, owner)
        })
    }

    pub fn preparing(
        &self,
        state: &mut policy::Preparation,
        now_ns: u64,
        modem: nm::Modem<'_>,
    ) -> Result<(u64, Pin), Error> {
        need(matches!(self.work.goal, Goal::Preparing))?;
        let owner = self.owner();
        let op = self.scope.op;
        let first = &self.work.first;
        let id = first.with_read(owner, |read| {
            state.checked(
                op,
                now_ns,
                policy::PrepareRead {
                    owner,
                    last_owner: owner,
                    modem,
                    read,
                },
            )
        })?;
        let pin = Pin {
            op,
            epoch: self.scope.epoch.clone(),
            owner: owner.into(),
            device: first.path()?.into(),
            active: first.active()?.into(),
            profile: first.profile()?.path.clone(),
        };
        Ok((id, pin))
    }

    pub fn still_preparing(
        &self,
        state: &mut policy::Preparation,
        now_ns: u64,
    ) -> Result<u64, Error> {
        let Goal::Recheck(pin) = &self.work.goal else {
            return Err(Error::WrongState);
        };
        let end = &self.work.end;
        let root_lists = self.work.first.root.path_refs();
        let active_lists = end.active.path_refs();
        let device_lists = end.device.path_refs();
        state.finish(
            self.scope.op,
            now_ns,
            policy::StillPreparing {
                owner: self.owner(),
                root: &self.work.first.root.fields(&root_lists),
                path: &pin.profile,
                version: end.version,
                active: &pin.active,
                active_props: &end.active.fields(&active_lists),
                device: &pin.device,
                device_props: &end.device.fields(&device_lists),
            },
        )
    }

    /// Save profile_path() separately after a successful watch, so the
    /// next inactive survey can request the exact same profile.
    pub fn recovery(
        self,
        state: &mut policy::Recovery,
        now_ns: u64,
        fresh: policy::Evidence<'_>,
    ) -> Result<Option<Intent>, Error> {
        need(matches!(self.work.goal, Goal::Recovery { .. }))?;
        if !self.scope.current_recovery() {
            return Err(Error::Stale);
        }
        let second = self.work.second.as_ref().ok_or(Error::WrongState)?;
        let owner = self.owner();
        let end = &self.work.end;
        let lists = end.device.path_refs();
        let action = self.work.first.with_read(owner, |first| {
            second.with_read(owner, |again| {
                let final_read = policy::FinalRead {
                    owner,
                    path: &second.profile()?.path,
                    version: end.version,
                    device: second.path()?,
                    props: &end.device.fields(&lists),
                };
                let survey = policy::Survey {
                    owner,
                    first,
                    second: again,
                    end: final_read,
                    fresh,
                };
                let directed = state.checked(self.scope.op, now_ns, survey)?;
                Ok(match directed.action {
                    policy::Action::Remembered => None,
                    policy::Action::Activate { path, device, .. } => Some(Action::Activate {
                        path: path.into(),
                        device: device.into(),
                    }),
                    policy::Action::Deactivate { active, .. } => {
                        let link = self.work.release()?;
                        need(link.path.as_ref() == active)?;
                        Some(Action::Deactivate(link))
                    }
                })
            })
        })?;
        Ok(action.map(|action| Intent {
            scope: self.scope,
            action,
        }))
    }

    /// Scheduling hint only. The activation still requires the complete
    /// directed target and selection checks below.
    pub fn latched_idle(&self) -> bool {
        self.work.latched_idle()
    }

    /// A target is always pinned to the requested slot's interface, Udi,
    /// unique device identifier and the exact re-read activation or profile.
    pub fn target(self, modem: nm::Modem<'_>, roaming: bool) -> Result<Intent, Error> {
        self.target_after_selection(modem, roaming, None, false)
    }

    /// The directed read must still refer to exactly the profile and
    /// operation that produced the watched and persisted data-SIM change.
    /// `refused`: the caller answered the last Connect of this device with
    /// SimWrong, and none has been admitted since.
    pub fn target_after_selection(
        self,
        modem: nm::Modem<'_>,
        roaming: bool,
        selected: Option<policy::SelectedProfile<'_>>,
        refused: bool,
    ) -> Result<Intent, Error> {
        let grant = if let Some(selected) = selected {
            let Goal::Target {
                slot,
                port,
                path: Some(path),
                disconnect: false,
            } = &self.work.goal
            else {
                return Err(Error::Stale);
            };
            let profile = self.work.first.profile()?;
            if self.scope.op.binding.slot != *slot
                || *port != PORTS[*slot as usize]
                || path != &profile.path
                || profile.rechecked != Some(profile.version)
                || !selected.matches(self.scope.op, path, profile.version)
            {
                return Err(Error::Stale);
            }
            Grant::Selected
        } else if refused {
            Grant::Refused
        } else {
            Grant::None
        };
        let action = self.work.target(modem, roaming, None, grant)?;
        Ok(Intent {
            scope: self.scope,
            action,
        })
    }
}

pub enum Completion {
    Read(Snapshot),
    Failed { op: Operation, error: Error },
    Applied { op: Operation, outcome: Outcome },
}

impl Completion {
    pub fn operation(&self) -> Operation {
        match self {
            Self::Read(s) => s.operation(),
            Self::Failed { op, .. } | Self::Applied { op, .. } => *op,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Manager {
    Modem,
    Network,
}

pub enum Notice {
    Complete(Completion),
    OwnerChanged {
        manager: Manager,
        cancelled: Option<Completion>,
    },
    SettingsChanged {
        cancelled: Option<Completion>,
    },
    WwanEnabled {
        enabled: bool,
        cancelled: Option<Completion>,
    },
}
