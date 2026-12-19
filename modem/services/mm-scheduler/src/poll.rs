//! Ordering contract for Modemd.poll. Values are already checked by the
//! corresponding owners. No state parser, APN policy or recovery engine here.

use crate::Config;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub state_available: bool,
    pub present: bool,
    pub connected: bool,
    pub link_missing: bool,
    pub locked: bool,
    pub data_off: bool,
    pub recovery_bound: bool,
    pub state_changed: bool,
    /// Result of network-core freshness, PDN and first-alias grace checks.
    pub session: bool,
    pub secondary_ims: bool,
    pub addresses_changed: bool,
    /// The primary recovery engine owns the strict 20 s delay.
    pub recovery_due: bool,
    pub authority_current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    RadioEvents,
    BluetoothPoll,
    BluetoothAuto,
    State,
    SecondaryUnavailable,
    StopIms,
    Hide,
    Radio,
    Operator,
    Disconnect,
    SimLock,
    UnlockRequired,
    PrimaryState,
    Locked,
    Show,
    ForgetRecovery,
    ModemProperties,
    Registration,
    StateChanged,
    SimIdentity,
    Mms,
    CellBroadcast,
    Profile,
    DataPolicy,
    VoiceInterface,
    ImsPoll,
    VoiceCleanup,
    WithdrawChanged,
    Remember,
    NetworkUp,
    Withdraw,
    NetworkDown,
    Secondary,
    SecondaryData,
    SecondaryReady,
    SecondaryHome,
    SelectData,
    Authority,
}

impl Config {
    /// Iterate only for an owned poll. A failed state sample cuts the plan
    /// short before radio, profile and data work. The native owner may have
    /// already performed the State/Properties steps as part of one refresh.
    pub fn poll_order(self, f: Facts) -> impl Iterator<Item = Step> {
        self.observation(f.state_available)
            .chain(self.publication(f))
            .chain(self.policy(f))
            .chain(self.recovery(f))
    }

    pub(crate) fn observation(self, ok: bool) -> impl Iterator<Item = Step> {
        use Step::*;
        [
            self.radio_events.then_some(RadioEvents),
            Some(BluetoothPoll),
            Some(BluetoothAuto),
            Some(State),
            (!ok && self.secondary).then_some(SecondaryUnavailable),
            (!ok).then_some(StopIms),
            (!ok).then_some(Hide),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn publication(self, f: Facts) -> impl Iterator<Item = Step> {
        use Step::*;
        let ok = f.state_available;
        let lost = ok && f.connected && f.link_missing;
        let data_disconnect = ok && f.connected && !lost && f.data_off;
        [
            ok.then_some(Radio),
            ok.then_some(Operator),
            lost.then_some(Disconnect),
            ok.then_some(SimLock),
            ok.then_some(UnlockRequired),
            ok.then_some(PrimaryState),
            (ok && f.locked).then_some(Locked),
            (ok && f.locked).then_some(Show),
            (ok && f.data_off && f.recovery_bound).then_some(ForgetRecovery),
            data_disconnect.then_some(Disconnect),
            ok.then_some(ModemProperties),
            ok.then_some(Registration),
            (ok && f.present && !f.locked && f.state_changed).then_some(StateChanged),
            ok.then_some(SimIdentity),
            ok.then_some(Mms),
            ok.then_some(CellBroadcast),
            ok.then_some(Profile),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn policy(self, f: Facts) -> impl Iterator<Item = Step> {
        use Step::*;
        let ok = f.state_available;
        [
            ok.then_some(DataPolicy),
            (ok && !f.secondary_ims).then_some(VoiceInterface),
            ok.then_some(ImsPoll),
            ok.then_some(VoiceCleanup),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn recovery(self, f: Facts) -> impl Iterator<Item = Step> {
        use Step::*;
        let ok = f.state_available;
        let connected = ok && f.connected && !f.link_missing && !f.data_off;
        let session = ok && f.session;
        let changed = connected && session && f.addresses_changed;
        let down = connected && !session;
        [
            changed.then_some(WithdrawChanged),
            session.then_some(Show),
            (session && connected && !changed).then_some(Remember),
            (session && !connected && !f.data_off && f.recovery_due).then_some(NetworkUp),
            down.then_some(Withdraw),
            down.then_some(NetworkDown),
            (ok && self.secondary).then_some(Secondary),
            (ok && self.secondary_data).then_some(SecondaryData),
            ok.then_some(SecondaryReady),
            ok.then_some(SecondaryHome),
            ok.then_some(SelectData),
            (ok && f.authority_current).then_some(Authority),
        ]
        .into_iter()
        .flatten()
    }
}
