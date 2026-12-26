//! Single dispatch loop. All views are derived from the same committed sample.
#[path = "authority.rs"]
mod authority;
#[path = "callback.rs"]
mod callback;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "carrier.rs"]
mod carrier;
#[cfg(not(feature = "guest"))]
#[path = "cb_adapter.rs"]
pub(crate) mod cb_adapter;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "connect_wait.rs"]
mod connect_wait;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "controls_live.rs"]
mod controls_live;
#[path = "help_line.rs"]
mod help_line;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_live.rs"]
mod ims_live;
#[path = "ims_registration.rs"]
mod ims_registration;
#[cfg(not(feature = "guest"))]
#[path = "incoming_policy.rs"]
mod incoming_policy;
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
#[path = "initial_snapshot.rs"]
mod initial_snapshot;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "line_services.rs"]
mod line_services;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "line_status.rs"]
mod line_status;
#[cfg(not(feature = "guest"))]
#[path = "mailbox.rs"]
mod mailbox;
#[path = "mms_delivery.rs"]
mod mms_delivery;
#[path = "mms_publication.rs"]
mod mms_publication;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "mobile_data.rs"]
mod mobile_data;
#[path = "operator_display.rs"]
mod operator_display;
#[path = "outgoing.rs"]
mod outgoing;
#[path = "paired_invoke.rs"]
mod paired_invoke;
#[path = "publish.rs"]
mod publish;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "radio_live.rs"]
mod radio_live;
#[cfg(test)]
#[path = "service_startup_57.rs"]
mod service_startup_57;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "shutdown.rs"]
mod shutdown;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "sim_book.rs"]
mod sim_book;
#[path = "sim_call.rs"]
mod sim_call;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "sim_facility.rs"]
mod sim_facility;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "sim_lock_live.rs"]
mod sim_lock_live;
#[cfg(all(test, feature = "service", not(feature = "guest")))]
pub(crate) use sim_lock_live::lab as sim_lock_lab;
#[cfg(not(feature = "guest"))]
#[path = "sim_links.rs"]
mod sim_links;
#[path = "sms_publication.rs"]
mod sms_publication;
#[cfg(test)]
#[path = "startup_state.rs"]
mod startup_state;
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
#[cfg_attr(
    not(all(feature = "service", not(feature = "guest"))),
    allow(dead_code)
)]
#[path = "stopped.rs"]
pub(crate) mod stopped;
#[path = "voicemail.rs"]
mod voicemail;
#[cfg(all(feature = "swu", not(feature = "guest")))]
#[path = "wifi_calling.rs"]
mod wifi_calling;
#[cfg(any(all(feature = "swu", not(feature = "guest")), test))]
#[cfg_attr(test, allow(dead_code))]
#[path = "wifi_quality.rs"]
mod wifi_quality;
#[cfg(any(all(feature = "swu", not(feature = "guest")), test))]
#[cfg_attr(test, allow(dead_code))]
#[path = "wifi_wish.rs"]
mod wifi_wish;
use crate::{
    api::{self, child},
    bus::*,
    engine::{Admission, Work},
    mm_properties,
    source::{Lines, Radio},
    transport::{Configuration, Transport},
    Result,
};
use a22x_telephony::{
    backend::{Backend, Id},
    subscription::{Binding, Line, LineState, Slot},
};
use dbus::{blocking::Connection, channel::Sender, Message, MessageType, MethodErr};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::time::Duration;

type Bound = HashMap<ObjectPath, (ObjectPath, u32, u64, u32)>;
type Children = HashMap<ObjectPath, (u32, u64, bool)>;

// The radio marker and data selection are independent of both card rows.
// Refresh them again after opening the transport and attaching the inbox,
// before publishing the name. The regular loop has its own data deadline.
fn projection_due(
    previous: &Lines,
    current: &Lines,
    tray_changed: bool,
    priming: bool,
    has_data: bool,
) -> bool {
    previous != current || tray_changed || (priming && has_data)
}

#[cfg(not(feature = "guest"))]
#[derive(Debug, PartialEq, Eq)]
enum Told {
    Same,
    /// The bus has it already: the first value, or a replaced modem.
    Note,
    Send,
}

/// What to do with CurrentModes of one modem.
#[cfg(not(feature = "guest"))]
fn modes_change(told: Option<(u32, u32)>, now: (u32, u32), replaced: bool) -> Told {
    match told {
        // A replaced modem was announced whole with this value.
        _ if replaced => Told::Note,
        Some(old) if old == now => Told::Same,
        // Once after a start, in case the object went out earlier.
        _ => Told::Send,
    }
}

// GIO derives the immediate child nodes from registered object paths.
// In particular, a service method table alone never creates a child.
fn exported_nodes(
    sim: bool,
    tray: bool,
    bearer: bool,
    objects: impl Iterator<Item = a22x_telephony::subscription::Service>,
) -> Vec<String> {
    use a22x_telephony::subscription::Service;
    let (mut calls, mut sms) = (false, false);
    if sim {
        for service in objects {
            calls |= service == Service::Voice;
            sms |= service == Service::Messaging;
            if calls && sms {
                break;
            }
        }
    }
    [
        ("Modem", sim || tray),
        ("SIM", sim),
        ("Call", calls),
        ("SMS", sms),
        ("Bearer", bearer && (sim || tray)),
    ]
    .into_iter()
    .filter(|(_, present)| *present)
    .map(|(name, _)| name.to_owned())
    .collect()
}

/// About half a minute of turns, longer than any registration step.
const DEFERRED_MAX: u16 = 240;

pub struct Manager<'a> {
    connection: &'a Connection,
    uid: u32,
    policy: Option<&'a crate::admission::Admission>,
    priming: bool,
    /// Consecutive data turns that had to be repeated.
    deferred: u16,
    unconfirmed: u16,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    ims_deferred: u16,
    radios: Lines,
    authority: authority::View,
    line_readers_waiting: bool,
    voicemail: voicemail::Published,
    registration: ims_registration::Published,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    initial_snapshot: Option<initial_snapshot::Gate>,
    operators: operator_display::Operators,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    facility: sim_facility::Published,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    sim_locks: sim_lock_live::SimLocks,
    #[cfg(not(feature = "guest"))]
    sims: sim_links::Links,
    #[cfg(not(feature = "guest"))]
    incoming_policy: incoming_policy::Policy,
    #[cfg(not(feature = "guest"))]
    mailboxes: mailbox::Mailboxes,
    backend: Backend,
    work: Work,
    /// Since when the service has been asked to stop.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    stop_asked: Option<u64>,
    #[cfg(not(feature = "guest"))]
    ims: crate::engine::ims_scheduler::Scheduler,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    live: ims_live::Driver,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    radio: Option<radio_live::Owner>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    controls: controls_live::Controls,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    books: sim_book::Books,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    line_services: line_services::LineServices,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    mobile_data: mobile_data::MobileData,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    line_status: line_status::LineStatus,
    /// The slot of the only ready card, see `data::only_line`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    only_line: Option<Slot>,
    /// The slot of the only card in the phone, the other one is empty.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    only_card: Option<Slot>,
    #[cfg(all(feature = "swu", not(feature = "guest")))]
    wifi_told: wifi_calling::Told,
    #[cfg(all(feature = "swu", not(feature = "guest")))]
    wifi_meters: [wifi_quality::Meter; 2],
    #[cfg(all(feature = "service", not(feature = "guest")))]
    waiting: connect_wait::Waiting,
    pending: HashMap<u64, authority::Pending>,
    outgoing: outgoing::Outgoing,
    help: help_line::HelpLine,
    names: authority::Names,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    hold: crate::power_hold::Hold,
    sent_states: sms_publication::Published,
    calls: publish::PublishedCalls,
    radio_updates: publish::RadioUpdates,
    mixer: a22x_audio_core::Properties,
    headsets: Vec<HeadsetRow>,
    data: Option<crate::data::Controller>,
    #[cfg(not(feature = "guest"))]
    _nm_watch: Option<a22x_data_service::nm::Watch<'a>>,
    projections: [Option<crate::bearers::View>; 2],
    callback: callback::Callback,
    unheard: a22x_telephony::unheard::Unheard,
    /// The published A22xCanAddCall of each line.
    can_add: [bool; 2],
    mms: mms_publication::Publication,
    #[cfg(not(feature = "guest"))]
    modes: Option<crate::modes::Controller>,
    /// CurrentModes as last told to the bus, per modem: a value is sent
    /// again only when it changes.
    #[cfg(not(feature = "guest"))]
    modes_told: [Option<(u32, u32)>; 2],
    /// The data SIM last seen. The selection is missing for a moment while
    /// the data sample renews, and must not flip the shown modes.
    #[cfg(not(feature = "guest"))]
    data_seen: Option<Slot>,
}

impl<'a> Manager<'a> {
    fn bus_epoch(connection: &Connection) -> Result<NonZeroU32> {
        let serial = connection
            .unique_name()
            .strip_prefix(":1.")
            .ok_or("instance")?
            .parse::<u32>()?;
        let epoch = serial
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .ok_or("epoch")?;
        Ok(epoch)
    }

    pub fn new(
        connection: &'a Connection,
        uid: u32,
        staging: Option<Configuration<'_>>,
        policy: Option<&'a crate::admission::Admission>,
        #[cfg(not(feature = "guest"))] run_ns: u64,
    ) -> Result<Self> {
        let epoch = Self::bus_epoch(connection)?;
        #[cfg(not(feature = "guest"))]
        let (incoming_policy, backend) = incoming_policy::start(policy, epoch);
        #[cfg(feature = "guest")]
        let backend = Backend::new(epoch);
        let mut service = Self {
            connection,
            uid,
            policy,
            priming: false,
            deferred: 0,
            unconfirmed: 0,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            ims_deferred: 0,
            radios: [None; 2],
            authority: Default::default(),
            line_readers_waiting: policy.is_some_and(crate::admission::Admission::waiting_for_pair),
            voicemail: Default::default(),
            registration: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            initial_snapshot: policy
                .is_some_and(crate::admission::Admission::waiting_for_pair)
                .then(initial_snapshot::Gate::default),
            #[cfg(not(feature = "guest"))]
            sims: sim_links::Links::new(epoch.get(), run_ns).map_err(|_| "SIM registry")?,
            #[cfg(not(feature = "guest"))]
            incoming_policy,
            #[cfg(not(feature = "guest"))]
            mailboxes: mailbox::start(policy),
            backend,
            #[cfg(not(feature = "guest"))]
            ims: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            live: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            stop_asked: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            radio: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            controls: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            books: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            line_services: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            mobile_data: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            line_status: Default::default(),
            #[cfg(all(feature = "swu", not(feature = "guest")))]
            wifi_told: Default::default(),
            #[cfg(all(feature = "swu", not(feature = "guest")))]
            wifi_meters: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            only_line: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            only_card: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            waiting: Default::default(),
            work: Work::new(
                staging
                    .map(|path| Transport::attach(path, uid, epoch.get()))
                    .transpose()
                    .map_err(|_| "staging unavailable")?,
            ),
            pending: HashMap::new(),
            outgoing: Default::default(),
            help: Default::default(),
            names: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            hold: Default::default(),
            sent_states: Default::default(),
            operators: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            facility: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            sim_locks: Default::default(),
            calls: Default::default(),
            radio_updates: Default::default(),
            mixer: Default::default(),
            headsets: Vec::new(),
            data: None,
            #[cfg(not(feature = "guest"))]
            _nm_watch: None,
            projections: [None; 2],
            callback: Default::default(),
            unheard: Default::default(),
            can_add: [false; 2],
            mms: Default::default(),
            #[cfg(not(feature = "guest"))]
            modes_told: [None; 2],
            #[cfg(not(feature = "guest"))]
            data_seen: None,
            #[cfg(not(feature = "guest"))]
            modes: policy.filter(|p| p.profile.mode_read).map(|p| {
                crate::modes::Controller::startup(p.profile.saved_networks().unwrap_or([30; 2]))
            }),
        };
        // A selected service can advertise CS voice only with all audio
        // dependencies pinned. The guest has neither a writer nor audio.
        #[cfg(not(feature = "guest"))]
        if let Some(approval) = policy {
            service._nm_watch = Some(a22x_data_service::nm::Watch::install(connection)?);
            crate::stage("data-files");
            service.data = Some(approval.profile.data()?);
            if approval.profile.cs_multi {
                service.work.enable_multi().map_err(|_| "call management")?;
            }
            if approval.profile.ims_groups() {
                service.work.enable_ims_groups().map_err(|_| "IMS calls")?;
            }
            service.callback.restore(approval.profile.emergency_call());
            crate::stage("audio-files");
            service.work.audio = Some(crate::audio::Controller::new(approval.profile.audio()?));
            #[cfg(feature = "service")]
            {
                service.work.cb =
                    cb_adapter::Controller::selected(&approval.profile, run_ns, epoch.get())?;
            }
        }
        service.work.voice_ready = policy.is_none() || service.work.audio.is_some();
        Ok(service)
    }
    #[cfg(not(feature = "guest"))]
    pub fn attach_inbox(&mut self) -> Result<()> {
        let policy = self.policy.ok_or("inbox requires explicit selection")?;
        self.work.attach_inbox(&mut self.backend, &policy.profile)
    }
    #[cfg(not(feature = "service"))]
    pub fn enable_adapter_fixture(&mut self) -> Result<()> {
        let policy = self.policy.ok_or("selected fixture only")?;
        policy.current(self.connection)?;
        self.mms.input = policy.profile.fixture_mms()?;
        self.work
            .enable_adapter_fixture(
                &self.backend,
                Self::bus_epoch(self.connection)?.get(),
                policy.profile.fixture_markers()?,
            )
            .map_err(|_| "adapter fixture")?;
        self.enable_cb()
    }
    #[cfg(not(feature = "service"))]
    pub fn enable_voice_fixture(&mut self, groups: bool) -> Result<()> {
        if self.policy.is_some() {
            return Err("unsupported profile".into());
        }
        self.work
            .enable_voice_fixture(groups)
            .map_err(|_| "private datagram required".into())
    }

    fn methods(&self) -> fn(&str) -> &'static [Method] {
        #[cfg(not(feature = "service"))]
        if self.work.voice_fixture.is_some() {
            return |iface| {
                if iface == EXT {
                    &[
                        ("GetSnapshot", "", "u a{o(outu)} a{o(utb)}"),
                        ("GetIncomingRules", "o t", "t a(ssss)"),
                        ("SetIncomingRule", "o t t (ssss)", "t"),
                        ("SetIncomingRuleFromItem", "o t t (osss)", "t"),
                        ("GetIncomingDecision", "o t o", "s"),
                        ("GetMobileLines", "", "u a{o(outu)}"),
                        ("GetDataPreferencePolicy", "", "u"),
                        ("GetVoicemail", "", "u a{o(outbbi)}"),
                        ("GetMailboxes", "", "u t a{o(outssb)}"),
                        ("SetMailbox", "o t t s", "t"),
                        ("GetImsRegistration", "", "u a{o(outu)}"),
                        ("VoiceOperations", "", "(uu)"),
                        ("Invoke", "o t o s av", "av"),
                    ]
                } else {
                    // The fixture always has the management of calls.
                    voice_methods(true)(iface)
                }
            };
        }
        voice_methods(self.work.voice.call_management(self.work.cs_multi))
    }

    fn send(&self, m: Message) -> Result<()> {
        // The second or third startup sample may differ from the first.
        // Commit it to the same projections used for Get, but never send a
        // public signal under a unique name before claiming MM.
        if self.priming && m.msg_type() == MessageType::Signal {
            return Ok(());
        }
        self.connection.send(m).map_err(|_| "bus disconnected")?;
        Ok(())
    }
    fn published_radio(&self, slot: Slot) -> Option<Radio> {
        let radio = self.radios[slot as usize]?;
        #[cfg(not(feature = "guest"))]
        if !self.sims.published(self.backend.line(slot).owner) {
            return None;
        }
        Some(radio)
    }
    fn visible(&self) -> impl Iterator<Item = (Slot, Radio)> + '_ {
        Slot::ALL
            .into_iter()
            .filter_map(|s| Some((s, self.published_radio(s)?)))
    }
    pub fn data_reply(&self, m: &Message) -> bool {
        if !matches!(m.msg_type(), MessageType::MethodReturn | MessageType::Error) {
            return false;
        }
        self.data.as_ref().is_some_and(|d| d.awaiting(m))
    }
    pub fn sensitive(m: &Message) -> bool {
        #[cfg(any(not(feature = "service"), not(feature = "guest")))]
        if m.msg_type() == MessageType::MethodCall
            && m.interface().as_deref() == Some(MODEM)
            && matches!(m.member().as_deref(), Some("Enable" | "SetCurrentModes"))
        {
            return true;
        }
        #[cfg(not(feature = "guest"))]
        if cb_adapter::sensitive(m) {
            return true;
        }
        m.msg_type() == MessageType::MethodCall
            && (m
                .interface()
                .zip(m.member())
                .is_some_and(|(i, f)| crate::bearers::contains(&i, &f))
                || matches!(
                    m.interface().as_deref(),
                    Some(EXT | VOICE | MESSAGING | CALL | SMS | USSD | AUDIO)
                ))
    }

    pub fn mutating(m: &Message) -> bool {
        #[cfg(not(feature = "guest"))]
        if incoming_policy::handles(m) {
            return incoming_policy::edits(m);
        }
        #[cfg(not(feature = "guest"))]
        if mailbox::handles(m) {
            return mailbox::edits(m);
        }
        #[cfg(not(feature = "guest"))]
        if cb_adapter::sensitive(m) {
            return m.interface().as_deref() == Some(cb_adapter::CELL)
                && m.member().as_deref() != Some("List");
        }
        #[cfg(not(feature = "service"))]
        if m.interface().as_deref() == Some(EXT) && m.member().as_deref() == Some("VoiceOperations")
        {
            return false;
        }
        Self::sensitive(m)
            && !matches!(
                (m.interface().as_deref(), m.member().as_deref()),
                (
                    Some(EXT),
                    Some(
                        "GetSnapshot"
                            | "GetMobileLines"
                            | "GetVoicemail"
                            | "GetImsRegistration"
                            | "GetLineStatus"
                            | "GetFlightMode"
                            | "GetDataPreferencePolicy"
                    )
                ) | (Some(VOICE), Some("ListCalls"))
                    | (Some(MESSAGING), Some("List"))
            )
    }

    fn announce(
        &self,
        slot: Slot,
        old: Option<Radio>,
        new: Option<Radio>,
        replaced: bool,
        departing: Option<publish::Departure>,
    ) -> Result<()> {
        #[cfg(feature = "guest")]
        let _ = old;
        #[cfg(not(feature = "guest"))]
        let mut departing = departing;
        #[cfg(not(feature = "guest"))]
        if self.announce_sim_transition(slot, old, new, replaced, &mut departing)? {
            return Ok(());
        }
        if replaced {
            return self.announce_replacement(slot, departing, new);
        }
        Ok(())
    }

    // A clean stop or a confirmed adapter retirement requires that nothing
    // is in progress and that the published SIM bindings are still current.
    fn passive(&mut self, lines: Lines) -> Result<()> {
        // As they are published: a card can wait for the end of a call.
        let (lines, _) = self.help_keeps(lines, None);
        let policy = self.policy.ok_or("missing pair")?;
        policy.profile.no_pending_effects()?;
        if !self.pending.is_empty()
            || self.children().values().any(|entry| entry.2)
            || lines.map(|r| r.map(|info| (info.owner, info.status.unlocked())))
                != self
                    .radios
                    .map(|r| r.map(|info| (info.owner, info.status.unlocked())))
        {
            crate::stage("retiring-unconfirmed");
            return Err("unconfirmed retirement".into());
        }
        #[cfg(not(feature = "guest"))]
        {
            #[cfg(feature = "service")]
            if !self.live.idle() {
                return Err("IMS owner still active".into());
            }
            if !self.ims.idle(&self.work) || !self.work.profile_idle(&self.backend) {
                crate::stage("retiring-work");
                return Err("work in progress".into());
            }
            if self.data.as_ref().is_some_and(|d| !d.retiring_idle()) {
                crate::stage("retiring-data");
                return Err("data busy".into());
            }
            if self
                .work
                .cb
                .as_ref()
                .is_some_and(cb_adapter::Controller::busy)
            {
                crate::stage("retiring-cb");
                return Err("CB work".into());
            }
            if self
                .work
                .incoming
                .as_ref()
                .is_some_and(|rx| rx.needs_sample())
            {
                crate::stage("retiring-receipt");
                return Err("inbox work".into());
            }
            self.work
                .io()
                .and_then(|io| io.ready())
                .map_err(|_| "transport stopped")?;
        }
        Ok(())
    }

    /// An error of mobile data. Only the data starts again: both lines, their
    /// VoLTE clients and calls belong to other parts of this service. The
    /// loss of the modem itself is found by `Source`, and ends everything.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn data_failed(&mut self, why: &str, lines: Option<[Option<Binding>; 2]>) -> Result<()> {
        let call = Slot::ALL
            .map(|slot| self.backend.line(slot).owner)
            .into_iter()
            .any(|owner| self.work.line_call(&self.backend, owner));
        let policy = self.policy.ok_or("data owner")?;
        let data = self.data.as_mut().ok_or("data owner")?;
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        let owners = lines.unwrap_or(data.owners());
        let renewed = data.renew(
            &mut self.work,
            owners,
            lines.is_some(),
            now,
            |profiles| policy.profile.data_parts(profiles).ok(),
            |marker| policy.profile.set_aside(marker),
        );
        eprintln!("a22x-modemd: mobile data starts again after an error ({why}, {renewed:?})");
        // The writer is stopped by another operation than the data. Only a
        // new process may write again, but a call is worth more than that.
        if renewed.is_err() && !call {
            return Err(format!("{why}, the writer is stopped").into());
        }
        // No request for a connection outlives the owner that had taken it.
        let asked: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(serial, p)| Some((*serial, p.for_data()?)))
            .collect();
        for (serial, owner) in asked {
            if !self.work.completed.iter().any(|c| c.serial == serial) {
                self.work.completed.push(crate::engine::Completion {
                    owner,
                    serial,
                    result: Err(a22x_telephony::Error::Aborted),
                });
            }
        }
        (self.unconfirmed, self.deferred) = (0, 0);
        Ok(())
    }

    #[cfg(not(all(feature = "service", not(feature = "guest"))))]
    fn data_failed(&mut self, why: &str, _: Option<[Option<Binding>; 2]>) -> Result<()> {
        Err(why.to_owned().into())
    }

    pub fn update(
        &mut self,
        input: impl Into<crate::source::Publication>,
        notify: bool,
    ) -> Result<()> {
        self.priming = !notify;
        let result = self.update_lines(input.into(), notify);
        self.priming = false;
        // Count completed source samples even when the committed radios
        // were unchanged. Priming and repeated publication are not samples.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if notify && result.is_ok() && self.initial_snapshot.is_some() {
            if self
                .policy
                .is_some_and(crate::admission::Admission::waiting_for_pair)
            {
                let pair = self.generations();
                if let Some(gate) = &mut self.initial_snapshot {
                    gate.observe(pair, std::time::Instant::now());
                    // Every later answer would be a refusal, and the start
                    // of the whole telephony waited for the time limit.
                    if gate.refused() {
                        self.policy.inspect(|p| p.adapter_missed());
                        self.initial_snapshot = None;
                        crate::note(
                            "SIM changed while the adapter was binding, MM starts without it",
                        );
                    }
                }
            } else {
                self.initial_snapshot = None;
            }
        }
        result
    }

    fn update_lines(&mut self, input: crate::source::Publication, notify: bool) -> Result<()> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let ps_gap = input.ps_gap.filter(|_| {
            self.data
                .as_ref()
                .is_some_and(|d| d.mode_connected(Slot::One))
        });
        let watch_changed = self.data.as_mut().is_some_and(|d| d.primary_watch(&input));
        #[cfg(not(all(feature = "service", not(feature = "guest"))))]
        let (lines, tray) = input.split();
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let (lines, tray) = { input.split() };
        #[cfg(feature = "swu")]
        let mut lines = lines;
        #[cfg(feature = "swu")]
        for (slot, line) in Slot::ALL.into_iter().zip(&mut lines) {
            if let Some(radio) = line.as_mut().filter(|_| self.wifi_over(slot).registered) {
                radio.in_air();
            }
        }
        let (lines, tray) = self.help_keeps(lines, tray);
        self.end_lost_draft(Some(&lines))?;
        self.help_withdraw(&lines, tray.is_some())?;
        let mut departing = if notify {
            self.departing_modems(&lines)
        } else {
            [None, None]
        };
        #[cfg(not(feature = "guest"))]
        let primary_changed = {
            let had_bearer = tray.is_some() && self.data_view(Slot::One).is_some();
            self.sims
                .primary_display(tray, lines[0], had_bearer)
                .map_err(|_| "incoherent primary display")?
        };
        #[cfg(feature = "guest")]
        let primary_changed = tray.is_some();
        let previous = self.radios;
        if !watch_changed
            && !projection_due(
                &previous,
                &lines,
                primary_changed,
                self.priming,
                self.data.is_some(),
            )
        {
            return Ok(());
        }
        let mut replaced = [false; 2];
        for slot in Slot::ALL {
            let i = slot as usize;
            if previous[i] == lines[i] {
                continue;
            }
            let prior = self.backend.line(slot);
            let fresh = lines[i].map(|r| r.owner) != previous[i].map(|r| r.owner);
            replaced[i] = fresh;
            #[cfg(all(feature = "service", not(test)))]
            if fresh {
                let state = lines[i].map(|r| r.status);
                eprintln!("a22x-modemd: SIM{} now {state:?}", i + 1);
            }
            let generation = prior
                .owner
                .generation
                .checked_add(u64::from(fresh))
                .ok_or("epoch exhausted")?;
            if fresh && self.backend.helps(prior.owner) {
                self.work
                    .close_help(prior.owner)
                    .map_err(|_| "help withdrawal")?;
            }
            if fresh && prior.state.unlocked() {
                #[cfg(all(feature = "service", not(feature = "guest")))]
                self.work
                    .ims_ussd_line(prior.owner)
                    .map_err(|_| "USSI withdrawal")?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                self.live
                    .interrupt(&mut self.work, &self.backend, prior.owner)
                    .map_err(|_| "IMS withdrawal")?;
                if let Some(data) = &mut self.data {
                    let mut left = data.owners();
                    if data.interrupt(&mut self.work, prior.owner).is_err() {
                        left[i] = None;
                        self.data_failed("data withdrawal", Some(left))?;
                    }
                }
                self.work
                    .interrupt(&mut self.backend, prior.owner)
                    .map_err(|_| "withdrawal")?;
            }
            self.backend
                .update_line(Line {
                    owner: Binding { slot, generation },
                    state: lines[i].map_or(LineState::Absent, |r| r.status),
                })
                .map_err(|_| "unconfirmed transition")?;
            let air = lines[i].is_some_and(Radio::over_air);
            self.backend.serve_over_wifi(slot, air);
            #[cfg(not(feature = "guest"))]
            self.sims
                .update(self.backend.line(slot), lines[i])
                .map_err(|_| "SIM registration")?;
            if fresh && self.backend.line(slot).state.unlocked() {
                if let Some(data) = &mut self.data {
                    let owner = self.backend.line(slot).owner;
                    let mut lines = data.owners();
                    if data.bind(&mut self.work, owner).is_err() {
                        lines[i] = Some(owner);
                        self.data_failed("data binding", Some(lines))?;
                    }
                }
                self.work
                    .bind(
                        self.backend.line(slot).owner,
                        lines[i].ok_or("missing witness")?.owner,
                    )
                    .map_err(|_| "binding")?;
            }
        }
        #[cfg(not(feature = "guest"))]
        if replaced.contains(&true) || lines.iter().any(|r| r.is_none_or(|r| !r.status.unlocked()))
        {
            if let Some(modes) = self.modes.as_mut() {
                modes.invalidate();
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if replaced[1] {
            self.facility = Default::default();
        } else if replaced[0] || lines.iter().any(|r| r.is_none_or(|r| !r.status.unlocked())) {
            self.facility.invalidate_domains();
        }
        self.radios = lines;
        if let Some(d) = &mut self.data {
            use a22x_telephony::Error;
            // The session and the line change in two steps when a radio goes
            // off. Until both agree the last snapshot stays. Ending the
            // service here made every use of the flight mode restart it.
            match d.refresh(&mut self.work, lines) {
                Ok(()) => self.unconfirmed = 0,
                Err(Error::InProgress | Error::Stale | Error::WrongState | Error::Aborted)
                    if self.unconfirmed < DEFERRED_MAX =>
                {
                    self.unconfirmed += 1;
                    if self.unconfirmed == 1 {
                        crate::note("data snapshot postponed");
                    }
                }
                Err(_error) => {
                    #[cfg(all(feature = "service", not(test)))]
                    eprintln!("a22x-modemd: data snapshot ended ({_error:?})");
                    self.data_failed("unconfirmed data snapshot", None)?;
                }
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(([first, middle, last], same, waited)) = ps_gap.filter(|_| {
            self.data
                .as_ref()
                .is_some_and(|d| !d.mode_connected(Slot::One))
        }) {
            eprintln!(
                "a22x-modemd: data SIM1 PS cut {first}/{middle}/{last} same={same} waited={waited}"
            );
        }
        // A queued child change can share this turn with a SIM withdrawal
        // or replacement. Publish the final authority snapshot once, after
        // the parent signals, even when the child had queued a notification.
        let binding_changed = self.refresh_authority()? && notify;
        self.publish_batch(binding_changed)?;
        if notify {
            for slot in Slot::ALL {
                let i = slot as usize;
                if previous[i] != lines[i] || (slot == Slot::One && primary_changed) {
                    self.announce(
                        slot,
                        previous[i],
                        lines[i],
                        replaced[i],
                        departing[i].take(),
                    )?;
                }
            }
            #[cfg(not(feature = "guest"))]
            self.announce_modes(replaced)?;
            // Locked-to-locked transitions revoke internal generations but
            // do not announce a change to an already absent Authority1 row.
            if binding_changed {
                self.send(signal(ROOT, EXT, "Changed"))?;
                self.publish_voicemail()?;
                self.publish_registration()?;
            }
        }
        Ok(())
    }

    /// CurrentModes of both modems, as published.
    #[cfg(not(feature = "guest"))]
    pub(super) fn shown_modes(&self) -> Option<crate::modes::Values> {
        let data = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::mode_sim)
            .or(self.data_seen);
        Some(self.modes.as_ref()?.shown(data))
    }

    /// Send CurrentModes of a modem only when it differs from what the bus
    /// was last told. A replaced modem was announced whole and only notes
    /// its value. Before, every turn sent both values again, and every
    /// signal made each client read all four objects anew.
    #[cfg(not(feature = "guest"))]
    fn announce_modes(&mut self, replaced: [bool; 2]) -> Result<()> {
        if let Some(data) = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::mode_sim)
        {
            self.data_seen = Some(data);
        }
        let Some(now) = self.shown_modes() else {
            return Ok(());
        };
        for slot in Slot::ALL {
            let i = slot as usize;
            // A sample which is missing for a moment withdraws nothing on
            // the bus: keep what it was told, or the value went out again
            // after every gap.
            if self.radios[i].is_none() {
                continue;
            }
            match modes_change(self.modes_told[i], now[i], replaced[i]) {
                Told::Same => {}
                Told::Note => self.modes_told[i] = Some(now[i]),
                Told::Send => {
                    self.send(signal(&modem(slot), PROPS, "PropertiesChanged").append3(
                        MODEM,
                        properties! {"CurrentModes"=>now[i]},
                        Vec::<String>::new(),
                    ))?;
                    self.modes_told[i] = Some(now[i]);
                }
            }
        }
        Ok(())
    }

    fn data_view(&self, slot: Slot) -> Option<crate::bearers::View> {
        let r = self.radios[slot as usize]?;
        self.data
            .as_ref()?
            .view(self.backend.line(slot).owner, r.state())
    }

    fn announce_data(&mut self) -> Result<()> {
        for slot in Slot::ALL {
            let i = slot as usize;
            let current = self.data_view(slot);
            let previous = std::mem::replace(&mut self.projections[i], current);
            if previous == current {
                continue;
            }
            if let Some(old) = previous.filter(|v| current.is_none_or(|c| c.owner != v.owner)) {
                let withdrawn = crate::bearers::View {
                    config: Default::default(),
                    ..old
                };
                // A vanished data view need not mean a vanished modem.
                // The live owner publishes Bearers with its radio snapshot.
                let messages = if self.backend.line(slot).owner == old.owner {
                    withdrawn.configuration_changes(old.config)
                } else {
                    withdrawn.changes(old.config)
                };
                for msg in messages {
                    self.send(msg)?
                }
            }
            if let Some(current) = current {
                let baseline = previous
                    .filter(|view| view.owner == current.owner)
                    .map(|view| view.config)
                    .unwrap_or_default();
                for msg in current.configuration_changes(baseline) {
                    self.send(msg)?
                }
            }
        }
        Ok(())
    }

    /// What clients know of this service, for the time after it.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn known_objects(&self) -> Managed {
        self.managed()
    }

    fn managed(&self) -> Managed {
        // Clients built on libmm-glib (GNOME Calls) crash on an interface
        // of a ModemManager object they have no introspection data for.
        let out = self
            .visible()
            .map(|(slot, info)| {
                let mut fields = self.project(slot, info);
                fields.retain(|name, _| mm_interface(name));
                (modem(slot), fields)
            })
            .collect();
        #[cfg(not(feature = "guest"))]
        let out = {
            let mut out = out;
            self.add_tray_modem(&mut out);
            out
        };
        let mut out = out;
        self.help_managed(&mut out);
        out
    }
    fn allowed(&self, request: &Message, mutating: bool) -> bool {
        let Some(policy) = self
            .policy
            .filter(|_| request.interface().as_deref() != Some(EXT))
        else {
            return self.authorize_adapter(request, mutating);
        };
        self.request_uid(request)
            .is_some_and(|uid| policy.profile.client(uid).is_ok())
    }

    fn exported_bearer(&self, slot: Slot) -> Option<crate::bearers::View> {
        let view = self
            .published_radio(slot)
            .and_then(|_| self.data_view(slot));
        #[cfg(not(feature = "guest"))]
        let view = view.or_else(|| self.detached_bearer(slot));
        view
    }

    fn root_children(&self) -> Vec<String> {
        #[cfg(not(feature = "guest"))]
        let tray = self.sims.modem_only();
        #[cfg(feature = "guest")]
        let tray = false;
        let view = publish::InboxView::default();
        let objects = self
            .backend
            .objects()
            .filter(|o| self.work.enabled() && self.published_in(o, &view))
            .map(|o| o.state.service());
        let bearer = self.data.is_some()
            && (Slot::ALL
                .into_iter()
                .any(|s| self.exported_bearer(s).is_some())
                || self.mms_owner().is_some());
        let children = exported_nodes(self.visible().next().is_some(), tray, bearer, objects);
        #[cfg(not(feature = "guest"))]
        if self.work.cb.is_some() && self.cb_list().is_ok_and(|paths| !paths.is_empty()) {
            let mut children = children;
            self.cb_children(&mut children);
            return children;
        }
        children
    }

    fn discover(&self, path: &str) -> std::result::Result<(Interfaces, Vec<String>), MethodErr> {
        let (mut fields, children) = self.discover_line(path)?;
        self.help_discover(path, &mut fields);
        Ok((fields, children))
    }

    fn discover_line(
        &self,
        path: &str,
    ) -> std::result::Result<(Interfaces, Vec<String>), MethodErr> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(slot) = phonebook_slot(path) {
            return self
                .book_object(slot)
                .map(|fields| (fields, vec![]))
                .ok_or_else(|| MethodErr::no_path(&dbus::Path::from(path)));
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(slot) = line_services_slot(path) {
            return self
                .line_services_object(slot)
                .map(|fields| (fields, vec![]))
                .ok_or_else(|| MethodErr::no_path(&dbus::Path::from(path)));
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if path == MOBILE_DATA_PATH && self.policy.is_some() {
            return Ok((self.mobile_data_object(), vec![]));
        }
        if path == ROOT {
            let mut fields = root();
            if let Some(controller) = self.work.audio.as_ref() {
                let mut audio = audio_fields(controller.properties());
                audio.insert(HEADSETS.into(), value(headset_rows(controller)));
                fields.insert(AUDIO.into(), audio);
            }
            // Only validated introspection needs to enumerate the tree.
            return Ok((fields, vec![]));
        }
        #[cfg(not(feature = "guest"))]
        if let Some(view) = self.cb_discover(path) {
            return Ok(view);
        }
        #[cfg(not(feature = "guest"))]
        if let Some(fields) = self.tray_object(path) {
            return Ok((fields, vec![]));
        }
        if self.data.is_some() && path.strip_prefix(ROOT) == Some("/Bearer") {
            let mut paths: Vec<String> = Slot::ALL
                .into_iter()
                .filter_map(|s| self.exported_bearer(s))
                .map(|view| {
                    view.path()
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect();
            if self.mms_owner().is_some() {
                paths.push("1".into());
                paths.sort_unstable();
            }
            return Ok((Interfaces::new(), paths));
        }
        if path == a22x_bearer_core::MMS_BEARER {
            if let Some(fields) = self.mms_interfaces() {
                return Ok((fields, vec![]));
            }
        }
        for (slot, info) in self.visible() {
            if let Some(view) = self.data_view(slot).filter(|v| path == &*v.path()) {
                return Ok((view.discover(), vec![]));
            }
            if path == &*modem(slot) {
                return Ok((self.project(slot, info), vec![]));
            }
            if path == &*sim(slot) {
                return Ok((self.operator_card(slot, info), vec![]));
            }
        }
        if matches!(path.strip_prefix(ROOT), Some("/Modem" | "/SIM")) {
            let children = Slot::ALL
                .into_iter()
                .filter(|&slot| {
                    #[cfg(not(feature = "guest"))]
                    if slot == Slot::One
                        && self.sims.modem_only()
                        && path.strip_prefix(ROOT) == Some("/Modem")
                    {
                        return true;
                    }
                    self.published_radio(slot).is_some()
                })
                .map(|slot| (slot.number() - 1).to_string())
                .collect();
            return Ok((Interfaces::new(), children));
        }
        if self.work.enabled() {
            if matches!(path.strip_prefix(ROOT), Some("/Call" | "/SMS")) {
                let prefix = format!("{path}/");
                let view = publish::InboxView::default();
                let names = self
                    .backend
                    .objects()
                    .filter(|o| self.published_in(o, &view))
                    .filter_map(|o| {
                        child(o.id, o.state)
                            .strip_prefix(&prefix)
                            .map(str::to_owned)
                    })
                    .collect();
                return Ok((Interfaces::new(), names));
            }
            if let Some(object) = self
                .backend
                .objects()
                .find(|o| &*child(o.id, o.state) == path && self.published_child(o))
            {
                return Ok((self.object_view(object), vec![]));
            }
        }
        Err(MethodErr::no_path(&ObjectPath::from(path.to_owned())))
    }

    fn reply(&mut self, request: &Message) -> Reply {
        let path = request.path().ok_or_else(invalid)?;
        let iface = request.interface().ok_or_else(invalid)?;
        let member = request.member().ok_or_else(invalid)?;
        if let Some(reply) = self.service_properties(request) {
            return reply;
        }
        let (mut fields, children) = self.discover(&path)?;
        if !fields.is_empty() {
            fields.insert(PROPS.into(), Props::new());
        }
        fields.insert(INTROSPECT.into(), Props::new());
        fields.insert(PEER.into(), Props::new());
        if !fields.contains_key(&*iface) {
            return Err(MethodErr::no_interface(&*iface));
        }
        validate_with(request, &iface, &member, self.methods())?;
        if &*iface == EXT {
            if matches!(
                &*member,
                "GetMobileLines"
                    | "GetVoicemail"
                    | "GetImsRegistration"
                    | "GetLineStatus"
                    | "GetFlightMode"
                    | "GetDataPreferencePolicy"
            ) {
                self.mobile_lines_request(request)?;
            } else {
                self.authority_request(request, &*member != "GetSnapshot")?;
            }
        }
        let ret = request.method_return();
        match (&*iface, &*member) {
            (SIM, _) => Err(self.sim_call(request, &path, &member)),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            (PHONEBOOK, "List") => {
                if !self.allowed(request, false) {
                    return Err(failure("Unauthorized"));
                }
                let slot = phonebook_slot(&path).ok_or_else(|| failure("NotFound"))?;
                Ok(ret.append1(self.book_list(slot)?))
            }
            (AUDIO, "SelectHeadset") => {
                if !self.allowed(request, false) {
                    return Err(failure("Unauthorized"));
                }
                let text = request.read1::<&str>().map_err(|_| invalid())?;
                let address = a22x_audio_core::Address::parse(text).ok_or_else(invalid)?;
                let time = a22x_n084_io::clock().map_err(|e| failure(e.mm()))?;
                let ok = self
                    .work
                    .select_headset(address, time.monotonic_ns)
                    .map_err(|e| failure(e.mm()))?;
                Ok(ret.append1(ok))
            }
            (AUDIO, _) => {
                if !self.allowed(request, false) {
                    return Err(failure("Unauthorized"));
                }
                let value = request.read1::<bool>().map_err(|_| invalid())?;
                use a22x_audio_core::Request;
                let operation = match &*member {
                    "SetSpeaker" => Request::SetSpeaker(value),
                    "SetMute" => Request::SetMute(value),
                    "SetBluetooth" => Request::SetBluetooth {
                        on: value,
                        monotonic_ns: a22x_n084_io::clock()
                            .map_err(|e| failure(e.mm()))?
                            .monotonic_ns,
                    },
                    _ => return Err(failure("Unsupported")),
                };
                let ok = self.work.mix(operation).map_err(|e| failure(e.mm()))?;
                Ok(ret.append1(ok))
            }
            (INTROSPECT, "Introspect") => {
                let children = if &*path == ROOT {
                    self.root_children()
                } else {
                    children
                };
                Ok(ret.append1(describe(&fields, &children, self.methods(), signals)))
            }
            (PEER, "Ping") => Ok(ret),
            (PROPS, _) => mm_properties::property(request, &member, fields),
            (OM, "GetManagedObjects") => Ok(ret.append1(self.managed())),
            #[cfg(not(feature = "service"))]
            (EXT, "VoiceOperations") if self.work.voice_fixture.is_some() => {
                let ready = self.work.io().is_ok_and(|io| io.ready().is_ok());
                Ok(ret.append1((1u32, if ready { 7u32 } else { 0u32 })))
            }
            (EXT, "GetMobileLines") => {
                // A desktop read cannot admit an adapter or see its children.
                Ok(ret.append2(1u32, self.mobile_lines()))
            }
            (EXT, "GetVoicemail") => Ok(ret.append2(1u32, self.voicemail_snapshot())),
            (EXT, "GetImsRegistration") => Ok(ret.append2(1u32, self.ims_registration())),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            (EXT, "GetLineStatus") => Ok(ret.append2(1u32, self.line_status())),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            (EXT, "GetFlightMode") => Ok(ret.append1(self.flight_mode())),
            (EXT, "GetDataPreferencePolicy") => {
                // This describes only the policy compiled into the current
                // owner. It must not extend or reinterpret the mobile rights.
                Ok(ret.append1(a22x_network_core::nm::DATA_PREFERENCE_POLICY))
            }
            (EXT, "GetSnapshot") => {
                let (lines, objects) = self.snapshot();
                let waiting = self
                    .policy
                    .is_some_and(crate::admission::Admission::waiting_for_pair);
                #[cfg(all(feature = "service", not(feature = "guest")))]
                let objects = if waiting {
                    let unresolved = !self.pending.is_empty()
                        || self.backend.unresolved().is_some()
                        || Slot::ALL
                            .into_iter()
                            .any(|slot| self.work.sms.busy(slot) || self.work.sms.uncertain(slot));
                    self.initial_snapshot
                        .as_mut()
                        .ok_or_else(|| failure("Failed"))?
                        .check(&lines, objects, unresolved)
                        .map_err(failure)?
                } else {
                    objects
                };
                // Do not let an incomplete initial pair be written to
                // prepared.v1. Once admitted, publish removals normally.
                if lines.len() != 2 && waiting {
                    return Err(failure("WrongState"));
                }
                if let (Some(policy), Some(sender)) = (self.policy, request.sender()) {
                    if self.current_adapter(&sender) {
                        policy.observed(&sender, self.generations());
                    }
                }
                Ok(ret.append3(1u32, lines, objects))
            }
            (SIMPLE, "GetStatus") => {
                Ok(ret.append1(mm_properties::simple_status(fields).map_err(|e| failure(e.mm()))?))
            }
            #[cfg(not(feature = "guest"))]
            (cb_adapter::CELL, "List") => Ok(ret.append1(self.cb_list()?)),
            (VOICE, "ListCalls") | (MESSAGING, "List") => {
                let name = if &*iface == VOICE {
                    "Calls"
                } else {
                    "Messages"
                };
                let paths = fields[&*iface][name]
                    .0
                    .as_any()
                    .downcast_ref::<Vec<ObjectPath>>()
                    .ok_or_else(invalid)?;
                Ok(ret.append1(paths.clone()))
            }
            (MODEM, "ListBearers") => {
                let paths = fields[MODEM]["Bearers"]
                    .0
                    .as_any()
                    .downcast_ref::<Vec<ObjectPath>>()
                    .ok_or_else(invalid)?;
                Ok(ret.append1(paths.clone()))
            }
            _ => Err(failure("Unsupported")),
        }
    }
    #[cfg(not(feature = "guest"))]
    pub(crate) fn ims_fds(&self) -> Vec<std::os::fd::RawFd> {
        let mut fds = Vec::new();
        for fd in self.ims.poll_fds(&self.work) {
            if fd >= 0 && !fds.contains(&fd) {
                fds.push(fd);
            }
        }
        #[cfg(feature = "service")]
        for fd in self.live.fds() {
            if fd >= 0 && !fds.contains(&fd) {
                fds.push(fd);
            }
        }
        fds
    }

    /// Move the packets of a call over Wi-Fi. False without such a call.
    #[cfg(all(feature = "swu", not(test)))]
    pub(crate) fn carry(&mut self) -> bool {
        self.live.carry()
    }
    #[cfg(feature = "swu")]
    pub(crate) fn turned(&self, _ns: u64) {
        #[cfg(not(test))]
        self.live.turned(_ns);
    }
    #[cfg(all(feature = "swu", test))]
    pub(crate) fn carry(&mut self) -> bool {
        false
    }

    pub fn wait(&self) -> Duration {
        let upper = Duration::from_millis(if self.pending.is_empty() { 150 } else { 12 });
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let upper = if self.controls_busy() {
            upper.min(Duration::from_millis(30))
        } else if self.sim_locks_listening() {
            // Only the pace: no other work waits for this answer.
            upper.min(Duration::from_millis(60))
        } else {
            upper
        };
        #[cfg(not(feature = "guest"))]
        let ims_deadline = self.ims.deadline_ns(&self.work);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let ims_deadline = ims_deadline.into_iter().chain(self.live.deadline()).min();
        #[cfg(not(feature = "guest"))]
        let ims_deadline = ims_deadline
            .into_iter()
            .chain(
                self.work
                    .cb
                    .as_ref()
                    .and_then(cb_adapter::Controller::deadline_ns),
            )
            .min();
        #[cfg(feature = "guest")]
        let ims_deadline: Option<u64> = None;
        let upper = self
            .work
            .operation_deadline()
            .into_iter()
            .chain(ims_deadline)
            .min()
            .and_then(|deadline| {
                a22x_n084_io::clock()
                    .ok()
                    .map(|now| Duration::from_nanos(deadline.saturating_sub(now.boot_ns)))
            })
            .map_or(upper, |remaining| upper.min(remaining));
        let upper = self
            .work
            .incoming
            .as_ref()
            .map_or(upper, |r| upper.min(r.wait()));
        let upper = self
            .data
            .as_ref()
            .map_or(upper, |controller| controller.wait(upper));
        #[cfg(not(feature = "guest"))]
        let upper = self
            .modes
            .as_ref()
            .map_or(upper, |controller| controller.wait(upper));
        #[cfg(not(feature = "service"))]
        let upper = self
            .work
            .voice_fixture
            .as_ref()
            .and_then(|a| a.wait())
            .map_or(upper, |d| d.min(upper));
        self.work
            .audio
            .as_ref()
            .and_then(|a| a.wait())
            .map_or(upper, |d| d.min(upper))
    }
    /// Keep the phone awake while a modem write waits for its result. Only
    /// the admitted service asks the power broker; in-memory otherwise.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn hold_turn(&mut self) {
        if self.policy.is_none() {
            return;
        }
        let busy = self.controls_busy() || self.line_services.busy();
        let Ok((open, writes, untracked)) = self.work.io().map(|io| io.writes()) else {
            return;
        };
        let Ok(now) = a22x_n084_io::clock().map(|c| c.boot_ns) else {
            return;
        };
        let activity = crate::power_hold::Activity {
            open: open || busy,
            writes,
            untracked,
        };
        self.hold.turn(now, activity, &mut crate::power_hold::Local);
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn take_registration(&mut self) -> Option<u32> {
        self.work.io().ok()?.take_registration()
    }

    /// How long a turn can be left out while the modem reports nothing. None
    /// whenever a request, a call, a message or any transition is open.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn rest(&self) -> Option<Duration> {
        self.rest_with(self.live.rest_deadline())
    }

    /// An inactive IMS line would return before reading any sample. Keep
    /// the current writer checks and every other timer's full 150 ms lead.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn idle_ims_sample(&self, source: &crate::source::Source) -> Option<u64> {
        let policy = self.policy?;
        if !policy.operational()
            || !self.ims.quiet()
            || self.ims.fault()
            || self.work.ims_voice_pending(&self.backend)
            || self.rest_with(self.live.timers())? <= crate::calm::TWO_WINDOWS
        {
            return None;
        }
        policy.current(self.connection).ok()?;
        let data = self.data.as_ref()?;
        let at = self.live.idle_sample(&self.work, |owner, home, prefs| {
            let line = self.backend.line(owner.slot);
            let current = data.line_home(owner);
            data.radio_on() == Some(true)
                && self.authority_binding(owner.slot) == Some(owner)
                && line.owner == owner
                && line.state.unlocked()
                && current == Some(home)
                && prefs.confirm(&policy.profile).is_ok()
        })?;
        if !self
            .live
            .same_network(policy, self.connection, source, self.radios)
        {
            return None;
        }
        (at > a22x_n084_io::clock().ok()?.boot_ns).then_some(at)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn quiet_except_data(&self) -> bool {
        self.initial_snapshot.is_none()
            && !self.controls_busy()
            && !self.books.busy()
            && !self.line_services.busy()
            && self.deferred == 0
            && self.ims_deferred == 0
            // A registered VoLTE client is the normal state of an idle
            // phone. Before, it kept all seven turns per second.
            && self.work.profile_resting(&self.backend)
            && self.modes.as_ref().is_none_or(crate::modes::Controller::idle)
            && self.work.incoming.as_ref().is_none_or(|rx| rx.resting())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn rest_with(&self, live: Option<u64>) -> Option<Duration> {
        if !self.pending.is_empty()
            || !self.quiet_except_data()
            || self.modes.as_ref().is_some_and(|m| !m.resting())
        {
            return None;
        }
        let now = a22x_n084_io::clock().ok()?.boot_ns;
        let data = self.data.as_ref().map_or(Some(u64::MAX), |d| d.rest(now))?;
        let timers = self
            .work
            .operation_deadline()
            .into_iter()
            .chain(self.ims.deadline_ns(&self.work))
            .chain(live)
            .chain(self.waiting.rest_deadline())
            .chain(self.help_deadline())
            .chain(self.books.deadline_ns())
            .chain([self.internet_deadline()?])
            .chain(self.line_services.deadline_ns())
            .chain(self.mobile_data.deadline_ns())
            .chain(self.mode_deadline())
            .chain(
                self.work
                    .cb
                    .as_ref()
                    .and_then(cb_adapter::Controller::deadline_ns),
            )
            .map(|at| at.saturating_sub(now))
            .fold(data, u64::min);
        let audio = self.work.audio.as_ref().and_then(|a| a.wait());
        Some(audio.map_or(Duration::from_nanos(timers), |a| {
            a.min(Duration::from_nanos(timers))
        }))
    }

    /// Which condition or timer keeps `rest` from a pause of 150 ms or more,
    /// for the journal of a phone that does not rest. Nothing personal.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn rest_reason(&self) -> &'static str {
        const SHORT: u64 = 150_000_000;
        let blocked = [
            (!self.pending.is_empty(), "pending request"),
            (self.initial_snapshot.is_some(), "initial snapshot"),
            (self.controls_busy(), "controls"),
            (self.books.busy(), "SIM file read"),
            (self.internet_deadline().is_none(), "first internet session"),
            (self.line_services.busy(), "line service"),
            (self.deferred != 0, "data turn deferred"),
            (self.ims_deferred != 0, "IMS turn deferred"),
            (!self.work.profile_resting(&self.backend), "profile work"),
            (
                !self
                    .modes
                    .as_ref()
                    .is_none_or(crate::modes::Controller::resting),
                "network modes",
            ),
            (
                !self.work.incoming.as_ref().is_none_or(|rx| rx.resting()),
                "incoming",
            ),
        ];
        if let Some((_, name)) = blocked.iter().find(|(on, _)| *on) {
            return name;
        }
        let Ok(now) = a22x_n084_io::clock().map(|c| c.boot_ns) else {
            return "clock";
        };
        let Some(data) = self.data.as_ref().map_or(Some(u64::MAX), |d| d.rest(now)) else {
            return self
                .data
                .as_ref()
                .map_or("data work", |d| d.rest_reason(now));
        };
        let near = |at: Option<u64>| at.is_some_and(|at| at.saturating_sub(now) < SHORT);
        let timers: [(bool, &'static str); 7] = [
            (data < SHORT, "data timer"),
            (near(self.work.operation_deadline()), "operation timer"),
            (near(self.ims.deadline_ns(&self.work)), "IMS timer"),
            (near(self.live.rest_deadline()), "IMS client pace"),
            (near(self.waiting.rest_deadline()), "held data request"),
            (near(self.books.deadline_ns()), "SIM file read timer"),
            (
                self.work
                    .audio
                    .as_ref()
                    .and_then(|a| a.wait())
                    .is_some_and(|d| d < Duration::from_nanos(SHORT)),
                "audio",
            ),
        ];
        timers
            .iter()
            .find(|(on, _)| *on)
            .map_or("none", |(_, name)| name)
    }

    // Buffered client requests can outlive the socket. An independent
    // bus-daemon reply must still bind this connection to MM before an
    // asynchronous receipt can settle a journal or dispatch another part.
    fn confirm_transport_owner(&self) -> Result<()> {
        if !self.owns_mm() {
            return Err("lost MM owner".into());
        }
        if let Some(policy) = self.policy {
            policy.current(self.connection)?;
        }
        Ok(())
    }

    fn check_pending_owner(&self) -> Result<()> {
        if let Some(policy) = self.policy.filter(|_| !self.pending.is_empty()) {
            policy.current(self.connection)?;
        }
        Ok(())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn read_point(&self) -> Option<a22x_data_service::ReadPoint> {
        let data = self.data.as_ref()?;
        if !self.policy?.operational()
            || self.pending.len() > 1
            || self
                .pending
                .keys()
                .next()
                .is_some_and(|id| data.mode_connect().is_none_or(|op| op.serial != *id))
            || !self.quiet_except_data()
            || !self.ims.quiet()
            || self.ims.fault()
            || self.work.ims_voice_pending(&self.backend)
        {
            return None;
        }
        data.read_point()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn walk_reply(&self, message: &Message) -> Option<a22x_data_service::ReadPoint> {
        self.read_point()?;
        self.data.as_ref()?.walk_reply(self.connection, message)
    }

    /// Keep both ownership checks even when the second scan has no
    /// completion to process. This grants no permission for later work.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn check_read_owner(&self) -> Result<()> {
        self.check_pending_owner()?;
        self.confirm_transport_owner()
    }

    pub fn poll(&mut self, source: &mut crate::source::Source) -> Result<()> {
        self.check_pending_owner()?;
        if self.work.enabled() {
            #[cfg(all(feature = "service", not(feature = "guest")))]
            {
                let at = crate::engine::boottime().map_err(|_| "clock")?;
                let cards = self.renewals_due(at);
                if cards != [false; 2] {
                    source.renew(cards);
                    // At once: nothing new may begin on the line before.
                    self.update(
                        source.publication().map_err(|_| "source epoch ended")?,
                        true,
                    )?;
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.radio_scan(source)?;
            #[cfg(any(not(feature = "service"), feature = "guest"))]
            self.work.scan().map_err(|_| "event snapshot")?;
            // One fresh answer of the bus per turn binds every receipt and
            // dispatch of this turn to MM: no message is read in between.
            let mut confirmed = false;
            for _ in 0..32 {
                let Some(event) = self.work.next_event().map_err(|_| "transport")? else {
                    break;
                };
                if !std::mem::replace(&mut confirmed, true) {
                    self.confirm_transport_owner()?;
                }
                // Never let a late response to the old card complete a
                // request after a hotplug between periodic samples.
                self.update(
                    source.publication().map_err(|_| "source epoch ended")?,
                    true,
                )?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if let Some(on) = crate::wire::ims_cp_receipt::packets(&event)
                    .filter(|_| self.authority_binding(event.owner.slot) == Some(event.owner))
                {
                    self.work.voice.receiving(event.owner, on);
                }
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if crate::wire::ims_cp_receipt::for_live_ims(&event, |slot| {
                    self.authority_binding(slot)
                }) {
                    if event.command == 0x1605 {
                        eprintln!(
                            "a22x-modemd: IMS command SIM{} Media observed RTP",
                            event.owner.slot.number()
                        );
                    }
                    self.live.sec(&event);
                }
                self.work
                    .event(&mut self.backend, event)
                    .map_err(|_| "invalid event")?;
            }
            #[cfg(not(feature = "guest"))]
            if !confirmed
                && (!self.pending.is_empty()
                    || !self.ims.idle(&self.work)
                    || !self.work.profile_idle(&self.backend))
            {
                self.confirm_transport_owner()?;
            }
            self.work
                .advance(&mut self.backend)
                .map_err(|_| "transport or event")?;
            #[cfg(not(feature = "guest"))]
            self.poll_cb(source)?;
            #[cfg(not(feature = "service"))]
            if self.work.adapter_fixture() {
                // A broadcast can refresh the committed card observation.
                // Recheck the MMS link against it immediately before receive.
                self.mms_step(source)?;
            }
            if let Some(rx) = self.work.incoming.as_ref().filter(|r| r.due()) {
                if rx.needs_sample() {
                    self.update(
                        source.publication().map_err(|_| "source epoch ended")?,
                        true,
                    )?;
                }
                let policy = self.policy.ok_or("inbox owner")?;
                let connection = self.connection;
                self.work
                    .receive(&mut self.backend, || {
                        policy
                            .verify_writer(connection)
                            .map_err(|_| a22x_telephony::Error::Aborted)
                    })
                    .map_err(|_| "inbox receipt")?;
            }
            // The programs ask for a SIM unless there is certainly one line.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            {
                if let Some(only) = crate::data::only_card(source.cards()) {
                    self.only_card = only;
                }
                let only = crate::data::only_line(source.cards());
                if std::mem::replace(&mut self.only_line, only) != only {
                    self.send(signal(ROOT, EXT, "Changed"))?;
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if self.only_card.is_some()
                && self
                    .policy
                    .is_some_and(crate::admission::Admission::one_card)
            {
                self.initial_snapshot = None;
                crate::note("only one SIM is in the phone, MM starts without the adapter");
            }
            // The data pass can complete Connect before publish removes
            // the matching MM request. Retain its identity for this turn only.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            let mode_connect =
                if self.pending.len() == 1 && self.modes.as_ref().is_some_and(|m| !m.idle()) {
                    self.data
                        .as_ref()
                        .and_then(crate::data::Controller::mode_connect)
                } else {
                    None
                };
            if let Some(data) = &mut self.data {
                // Consume one observation per data turn. Neither an old
                // generation nor a queued IMS result may authorize a switch.
                #[cfg(not(feature = "guest"))]
                {
                    let (queue, journal) = self.ims.parts();
                    self.work.profile_ims_owner(queue, journal);
                    #[cfg(feature = "service")]
                    data.recovery_frame(
                        self.projections,
                        self.pending.is_empty()
                            && self
                                .modes
                                .as_ref()
                                .is_none_or(crate::modes::Controller::idle)
                            && !self.ims.fault()
                            && Slot::ALL.into_iter().all(|slot| {
                                // A slot without a usable card has no line to publish.
                                let line = self.backend.line(slot);
                                (!line.state.unlocked() || self.sims.published(line.owner))
                                    && !self.ims.holds(line.owner)
                            }),
                    );
                }
                #[cfg(all(feature = "service", not(feature = "guest")))]
                data.set_held(self.waiting.held());
                #[cfg(all(feature = "service", not(feature = "guest")))]
                {
                    let call = Slot::ALL
                        .map(|s| self.backend.line(s).owner)
                        .into_iter()
                        .any(|owner| self.work.line_call(&self.backend, owner));
                    data.follow_cards(source.cards(), call, self.mobile_data.stand_in());
                }
                let turn = data.poll(
                    &mut self.work,
                    self.radios,
                    self.connection,
                    self.policy.ok_or("data owner")?,
                    #[cfg(not(feature = "guest"))]
                    (
                        source,
                        &self.backend,
                        self.modes
                            .as_ref()
                            .map(|m| m.values()[0].0)
                            .filter(|m| *m != 0),
                        self.sims.published(self.backend.line(Slot::One).owner),
                    ),
                );
                // A busy line or a sample that just changed is an ordinary
                // moment of a registering modem. Skip this turn. Only a
                // condition that does not pass, or an unresolved effect, ends
                // the service.
                match turn {
                    Ok(()) => self.deferred = 0,
                    Err(
                        a22x_telephony::Error::InProgress
                        | a22x_telephony::Error::Stale
                        | a22x_telephony::Error::WrongState,
                    ) if self.deferred < DEFERRED_MAX => {
                        self.deferred += 1;
                        if self.deferred == 1 {
                            crate::note("data turn deferred");
                            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                            if let Some(error) = data.deferred_sample() {
                                eprintln!("a22x-modemd: data passive sample {error:?}");
                            }
                        }
                    }
                    Err(error) => {
                        // The bare kind, without it the journal of a phone
                        // cannot tell which condition ended the service.
                        #[cfg(all(feature = "service", not(test)))]
                        eprintln!("a22x-modemd: data turn ended ({error:?})");
                        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                        data.note_open_work();
                        let _ = error;
                        self.data_failed("data event", None)?;
                    }
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.radio_step(source)?;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.controls_turn(source)?;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.publish_facility(source)?;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if self.data.is_some() {
                use a22x_telephony::Error;
                let mut aborted = false;
                let deferred = self.ims_turn(source, |live, turn| match live.poll(turn) {
                    Ok(()) => Ok(None),
                    Err(e @ (Error::InProgress | Error::Stale | Error::WrongState)) => Ok(Some(e)),
                    Err(e) => {
                        aborted = matches!(e, Error::Aborted);
                        Err(e)
                    }
                });
                if aborted {
                    self.finish_aborted_ringback(source);
                }
                // A local helper exit never settles the original IMS error.
                match deferred? {
                    None => self.ims_deferred = 0,
                    Some(_) if self.ims_deferred < DEFERRED_MAX => {
                        self.ims_deferred += 1;
                        if self.ims_deferred == 1 {
                            crate::note("IMS turn deferred");
                        }
                    }
                    Some(_) => return Err("IMS owner stalled".into()),
                }
            }
            // Sample the scheduler after the IMS turn. Data consumed an
            // earlier observation which cannot admit a second owner.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            let mode_clear = self.pending.len() <= 1
                && self.initial_snapshot.is_none()
                && !self.controls_busy()
                && !self.books.busy()
                && self.ims_deferred == 0
                && self.ims.quiet()
                && !self.ims.fault();
            #[cfg(all(feature = "service", not(feature = "guest")))]
            let mode_bindings = Slot::ALL.map(|s| self.ground_binding(s));
            #[cfg(not(feature = "guest"))]
            if let Some(data) = &mut self.data {
                #[cfg(not(feature = "service"))]
                if self.work.adapter_fixture() && self.modes.is_none() {
                    data.watch(
                        &mut self.work,
                        crate::data::lab::Watch {
                            core: &self.backend,
                            policy: self.policy.ok_or("fixture owner")?,
                            bus: self.connection,
                            source,
                            lines: self.radios,
                            views: self.projections,
                            idle: self.pending.is_empty(),
                        },
                    )
                    .map_err(|_| "recovery observation")?;
                }
                #[cfg(not(feature = "guest"))]
                if let Some(modes) = &mut self.modes {
                    #[cfg(feature = "service")]
                    let schedule = crate::modes::Schedule::observe(
                        mode_clear,
                        self.pending.keys().copied(),
                        mode_connect,
                        &self.work.completed,
                        || data.mode_connect(),
                    )
                    .with_data(
                        self.deferred,
                        data.deferred_sample(),
                        !self.work.completed.is_empty(),
                    );
                    modes.poll(
                        crate::modes::Context {
                            bus: self.connection,
                            policy: self.policy.ok_or("mode owner")?,
                            backend: &self.backend,
                            source,
                            lines: self.radios,
                            data,
                            #[cfg(feature = "service")]
                            schedule,
                            #[cfg(feature = "service")]
                            steady: &|work, data| {
                                let policy = self.policy?;
                                if !policy.operational() {
                                    return None;
                                }
                                let peers = self.live.steady(work, |owner, home, prefs| {
                                    let line = self.backend.line(owner.slot);
                                    let current = data.line_home(owner);
                                    mode_bindings[owner.slot as usize] == Some(owner)
                                        && line.owner == owner
                                        && line.state.unlocked()
                                        && current == Some(home)
                                        && prefs.confirm(&policy.profile).is_ok()
                                })?;
                                self.live
                                    .same_network(policy, self.connection, source, self.radios)
                                    .then_some(peers)
                            },
                        },
                        &mut self.work,
                    )?;
                    self.announce_modes([false; 2])?;
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.connect_turn()?;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.watch_cells(source);
            self.outgoing_turn()?;
            self.help_turn()?;
            self.publish()?;
            self.announce_live_operators(source)?;
            if let Some(audio) = &mut self.work.audio {
                audio.headset_poll(self.connection);
            }
            if self.work.incoming.as_ref().is_some_and(|r| r.faulted()) {
                self.connection.channel().flush();
                return Err("inbox unresolved".into());
            }
        }
        Ok(())
    }
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn ims_turn<R>(
        &mut self,
        source: &crate::source::Source,
        action: impl FnOnce(
            &mut ims_live::Driver,
            ims_live::Turn<'_>,
        ) -> std::result::Result<R, a22x_ims_runtime::Error>,
    ) -> Result<R> {
        let radio_on = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::radio_on)
            == Some(true);
        let bindings = Slot::ALL.map(|slot| self.authority_binding(slot).filter(|_| radio_on));
        for (slot, owner) in Slot::ALL.into_iter().zip(bindings) {
            let server = owner.and_then(|b| Some((b, self.books.conference(b)?)));
            self.work.set_conference_server(slot as usize, server);
        }
        // Over Wi-Fi a line has them while the mobile radio is off as well. The
        // provider has to know the card before there can be a grant for it.
        let cards = Slot::ALL.map(|slot| match radio_on {
            true => self.authority_binding(slot),
            false => self.projected_binding(slot),
        });
        let wishes = cards.map(|b| {
            b.and_then(|b| self.books.settings(b))
                .map(carrier::wish)
                .unwrap_or_default()
        });
        // Without an open inbox the network is told nothing. A trial can
        // name a line whose operator has no word about it yet.
        let open = self.work.ims_sms_open();
        let trial = self.policy.map_or([false; 2], |p| p.profile.ims_sms());
        let mut wishes = wishes;
        for (wish, trial) in wishes.iter_mut().zip(trial) {
            wish.smsip = open && (wish.smsip || trial);
        }
        #[cfg(all(feature = "swu", not(test)))]
        let profiles = cards.map(|owner| {
            let settings = self.books.settings(owner?)?;
            Some((owner?, settings.clone()))
        });
        action(
            &mut self.live,
            ims_live::Turn {
                slot: Slot::One,
                policy: self.policy.ok_or("IMS owner")?,
                bus: self.connection,
                source,
                lines: self.radios,
                bindings,
                wishes,
                #[cfg(all(feature = "swu", not(test)))]
                cards,
                #[cfg(all(feature = "swu", not(test)))]
                profiles,
                data: self.data.as_mut().ok_or("IMS data")?,
                operators: &mut self.operators,
                b: &mut self.backend,
                work: &mut self.work,
                scheduler: &mut self.ims,
            },
        )
        .map_err(|e| format!("IMS owner unresolved ({e:?})").into())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn before_poll(&self, message: &Message) -> bool {
        self.data
            .as_ref()
            .is_some_and(|data| data.before_poll(self.connection, message))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn inspection_deadline_ns(&self) -> Option<u64> {
        let at = self.data.as_ref()?.inspection_deadline_ns()?;
        (self.unconfirmed == 0 && self.pending.is_empty() && self.waiting.held() == [false; 2])
            .then_some(at)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn paired_choice_deadline_ns(&self) -> Option<u64> {
        self.data.as_ref()?.paired_choice_deadline_ns()
    }

    /// Keep the request for a later result, or answer it now.
    fn conclude(
        &mut self,
        m: Message,
        result: std::result::Result<(Binding, Admission), MethodErr>,
    ) -> Result<()> {
        match result {
            Ok((owner, Admission::Await(serial))) => {
                let pending = self.retain_reply(owner, m);
                if self.pending.insert(serial, pending).is_some() {
                    return Err("duplicate MM request".into());
                }
                self.publish()
            }
            Ok((_, Admission::Done(result))) => {
                self.publish()?;
                self.send(api::reply(&m, Ok(result)).map_err(|_| "reply")?)
            }
            Err(error) => {
                self.publish()?;
                self.send(error.to_message(&m))
            }
        }
    }

    /// Interface and method in the service's own words, None for any other.
    fn known(&self, m: &Message) -> Option<a22x_telephony::unheard::Known> {
        let (interface, member) = (m.interface()?, m.member()?);
        let interface = [
            CALL, VOICE, SMS, MESSAGING, USSD, MODEM, SIMPLE, BEARER, EXT, PROPS, OM,
        ]
        .into_iter()
        .find(|name| **name == *interface)?;
        let mut methods = self.methods()(interface).iter();
        let (member, ..) = methods.find(|(name, ..)| **name == *member)?;
        Some((interface, member))
    }

    pub fn accept(&mut self, m: Message) -> Result<()> {
        if m.msg_type() != MessageType::MethodCall {
            #[cfg(all(feature = "swu", not(feature = "guest"), not(test)))]
            if self.live.wifi_reply(self.connection, &m) {
                return Ok(());
            }
            if let Some(audio) = &mut self.work.audio {
                audio.headset_reply(self.connection, &m);
            }
            if let Some(data) = &mut self.data {
                if let Err(why) = data.dispatch(&mut self.work, self.connection, &m) {
                    self.data_failed(&why, None)?;
                }
                self.publish()?;
            }
            return Ok(());
        }
        if m.get_no_reply() {
            if let Some(line) = self.unheard.line(self.known(&m)) {
                eprintln!("a22x-modemd: {line}");
            }
            return Ok(());
        }
        self.help_open(&m)?;
        // Purely local policy. Never enter Invoke or any transport dispatch.
        #[cfg(not(feature = "guest"))]
        if incoming_policy::handles(&m) {
            let reply = self
                .incoming_request(&m)
                .unwrap_or_else(|e| e.to_message(&m));
            return self.send(reply);
        }
        #[cfg(not(feature = "guest"))]
        if mailbox::handles(&m) {
            let reply = self
                .mailbox_request(&m)
                .unwrap_or_else(|e| e.to_message(&m));
            return self.send(reply);
        }
        #[cfg(all(feature = "swu", not(feature = "guest")))]
        if wifi_calling::handles(&m) {
            let reply = self.wifi_request(&m).unwrap_or_else(|e| e.to_message(&m));
            return self.send(reply);
        }
        if let Some(reply) = self.confirm_retirement(&m) {
            return self.send(reply);
        }
        // A mode change is checked now and answered once the modem took it.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if m.interface().as_deref() == Some(MODEM)
            && m.member().as_deref() == Some("SetCurrentModes")
            && self.policy.is_some()
        {
            return match self.set_networks(&m) {
                Ok(()) => Ok(()),
                Err(error) => self.send(error.to_message(&m)),
            };
        }
        // A data request is kept until the service may write.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let m = match self.hold_connect(m)? {
            Some(m) => m,
            None => return Ok(()),
        };
        if Self::mutating(&m)
            && m.interface().as_deref() != Some(EXT)
            && self
                .policy
                .is_some_and(|p| !p.permit_write(self.connection, None))
        {
            #[cfg(not(test))]
            if let Some(member) = m.member() {
                eprintln!("a22x-modemd: {member} refused before writes are permitted");
            }
            return self.send(failure("Unauthorized").to_message(&m));
        }
        // The redial of a headset is a call, not a change of the route.
        if outgoing::redials(&m) || (Self::mutating(&m) && m.interface().as_deref() != Some(AUDIO))
        {
            return self.perform(m);
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if m.interface().as_deref() == Some(SIM) && self.policy.is_some() {
            return match self.sim_request(&m) {
                Ok(None) => Ok(()),
                Ok(Some(reply)) => self.send(reply),
                Err(error) => {
                    sim_lock_live::note_refusal(&m, &error);
                    self.send(error.to_message(&m))
                }
            };
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if m.interface().as_deref() == Some(LINE_SERVICES) {
            return match self.line_services_request(&m) {
                Ok(None) => Ok(()),
                Ok(Some(reply)) => self.send(reply),
                Err(error) => self.send(error.to_message(&m)),
            };
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if m.interface().as_deref() == Some(MOBILE_DATA) && self.policy.is_some() {
            let reply = self
                .mobile_data_request(&m)
                .unwrap_or_else(|e| e.to_message(&m));
            return self.send(reply);
        }
        let reply = self.reply(&m).unwrap_or_else(|e| e.to_message(&m));
        if m.interface().as_deref() == Some(AUDIO) {
            self.publish()?;
        }
        self.send(reply)
    }
}

#[cfg(all(test, not(feature = "guest")))]
mod modes_told_tests {
    use super::{modes_change, Told};

    /// A settled state: 1000 turns and polls with the same shown value
    /// send it once after a start and never again.
    #[test]
    fn a_settled_current_mode_is_sent_once_not_every_turn() {
        let mut told = None;
        let mut sent = 0;
        for turn in 0..1000 {
            // The poll site and the update site both ask every turn.
            for _ in 0..2 {
                match modes_change(told, (30, 0), false) {
                    Told::Send => {
                        sent += 1;
                        told = Some((30, 0));
                    }
                    Told::Note => told = Some((30, 0)),
                    Told::Same => {}
                }
            }
            assert!(turn == 0 || sent == 1);
        }
        assert_eq!(sent, 1);
        // A real change is sent once, a replaced modem only noted.
        assert_eq!(modes_change(told, (14, 0), false), Told::Send);
        assert_eq!(modes_change(Some((14, 0)), (14, 0), false), Told::Same);
        assert_eq!(modes_change(Some((14, 0)), (30, 0), true), Told::Note);
        assert_eq!(modes_change(None, (30, 0), true), Told::Note);
    }
}
