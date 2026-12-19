//! Ordered callbacks for the owner. Never request a bus name or subscribe
//! here. The existing MM dispatcher supplies each independently checked result.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    DoNotQueue,
    TerminateHighPriority,
    Run,
}

pub const CLAIM_ORDER: [Claim; 3] = [Claim::DoNotQueue, Claim::TerminateHighPriority, Claim::Run];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub radio_events: bool,
    pub secondary: bool,
    pub secondary_profile: bool,
    pub secondary_data: bool,
    /// Preserve the native 150 ms source profile when required. An owner
    /// with independent readiness may leave it off and schedule Source.
    pub native_source: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    SampleBlock,
    WatchProfileSettings,
    WatchProfileConnection,
    ExportSecondaryData,
    WatchDataSettings,
    WatchDataConnection,
    WatchWwan,
    ReadWwan,
    Enable(bool),
    GeneralTimer,
    InitialTimer,
    EventReader,
    CallTimer,
    MessageTimer,
    Poll,
    ImsPoll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Startup {
    pub epoch: u32,
    pub config: Config,
}

impl Startup {
    /// The reference object seed is diagnostic only. Native MM retains its
    /// own epoch/Id allocator. Never reuse this truncated seed as authority.
    pub fn legacy_seed(self) -> u32 {
        (self.epoch.wrapping_sub(1) & 0xffff) << 15
    }

    /// Record the monotonic paired-off mark only on a successful joint result.
    pub fn paired_off(self, blocked: bool, wwan: Option<bool>) -> bool {
        blocked && wwan == Some(false)
    }

    /// The WWAN read has a three second timeout. None represents failure.
    pub fn order(self, wwan: Option<bool>) -> impl Iterator<Item = Start> {
        use Start::*;
        let profile = self.config.secondary && self.config.secondary_profile;
        let data = self.config.secondary_data;
        [
            Some(SampleBlock),
            profile.then_some(WatchProfileSettings),
            profile.then_some(WatchProfileConnection),
            data.then_some(ExportSecondaryData),
            data.then_some(WatchDataSettings),
            data.then_some(WatchDataConnection),
            Some(WatchWwan),
            Some(ReadWwan),
            wwan.map(Enable),
            Some(GeneralTimer),
            Some(InitialTimer),
            Some(if self.config.radio_events {
                EventReader
            } else {
                CallTimer
            }),
            Some(MessageTimer),
            Some(Poll),
            Some(ImsPoll),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkEvent {
    /// Already verified against the subscribed owner and interface.
    Wwan(Option<bool>),
    /// Only a previously occupied name changing to a different owner counts.
    Owner { occupied: bool, changed: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkPlan {
    pub enable: Option<bool>,
    pub cancel_prepare: bool,
    pub invalidate_settings: bool,
    pub forget_binding: bool,
}

impl Config {
    pub(super) fn network(self, event: NetworkEvent) -> NetworkPlan {
        match event {
            NetworkEvent::Wwan(enable) => NetworkPlan {
                enable,
                ..NetworkPlan::default()
            },
            NetworkEvent::Owner {
                occupied: true,
                changed: true,
            } => NetworkPlan {
                enable: None,
                cancel_prepare: self.secondary_data,
                invalidate_settings: self.secondary_profile && self.secondary,
                forget_binding: true,
            },
            _ => NetworkPlan::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Terminate,
    StartupFailed,
    NameLost { bus_open: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleanup {
    CancelPrepare,
    StopRadioEvents,
    ShutdownIms,
    ReleaseName,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shutdown {
    pub code: u8,
    /// Request termination before teardown on a failed grant or name loss.
    pub request_quit: bool,
    pub(super) cancel: bool,
    pub(super) stop_radio: bool,
}

impl Shutdown {
    pub fn order(self) -> impl Iterator<Item = Cleanup> {
        use Cleanup::*;
        [
            self.cancel.then_some(CancelPrepare),
            self.stop_radio.then_some(StopRadioEvents),
            Some(ShutdownIms),
            Some(ReleaseName),
        ]
        .into_iter()
        .flatten()
    }
}
