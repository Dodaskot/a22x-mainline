//! Single dispatch loop. All views are derived from the same committed sample.
#[path = "authority.rs"]
mod authority;
#[cfg(not(feature = "guest"))]
#[path = "cb_adapter.rs"]
pub(crate) mod cb_adapter;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "connect_wait.rs"]
mod connect_wait;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "controls_live.rs"]
mod controls_live;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_live.rs"]
mod ims_live;
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
#[path = "initial_snapshot.rs"]
mod initial_snapshot;
#[path = "mms_delivery.rs"]
mod mms_delivery;
#[path = "mms_publication.rs"]
mod mms_publication;
#[path = "operator_display.rs"]
mod operator_display;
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
#[path = "sim_call.rs"]
mod sim_call;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "sim_facility.rs"]
mod sim_facility;
#[cfg(not(feature = "guest"))]
#[path = "sim_links.rs"]
mod sim_links;
#[path = "sms_publication.rs"]
mod sms_publication;
#[cfg(test)]
#[path = "startup_state.rs"]
mod startup_state;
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
    #[cfg(all(feature = "service", not(feature = "guest")))]
    initial_snapshot: Option<initial_snapshot::Gate>,
    operators: operator_display::Operators,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    facility: sim_facility::Published,
    #[cfg(not(feature = "guest"))]
    sims: sim_links::Links,
    backend: Backend,
    work: Work,
    #[cfg(not(feature = "guest"))]
    ims: crate::engine::ims_scheduler::Scheduler,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    live: ims_live::Driver,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    radio: Option<radio_live::Owner>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    controls: controls_live::Controls,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    waiting: connect_wait::Waiting,
    pending: HashMap<u64, authority::Pending>,
    sent_states: sms_publication::Published,
    calls: publish::PublishedCalls,
    radio_updates: publish::RadioUpdates,
    mixer: a22x_audio_core::Properties,
    data: Option<crate::data::Controller>,
    #[cfg(not(feature = "guest"))]
    _nm_watch: Option<a22x_data_service::nm::Watch<'a>>,
    projections: [Option<crate::bearers::View>; 2],
    mms: mms_publication::Publication,
    #[cfg(not(feature = "guest"))]
    modes: Option<crate::modes::Controller>,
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
            #[cfg(all(feature = "service", not(feature = "guest")))]
            initial_snapshot: policy
                .is_some_and(crate::admission::Admission::waiting_for_pair)
                .then(initial_snapshot::Gate::default),
            #[cfg(not(feature = "guest"))]
            sims: sim_links::Links::new(epoch.get(), run_ns).map_err(|_| "SIM registry")?,
            backend: Backend::new(epoch),
            #[cfg(not(feature = "guest"))]
            ims: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            live: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            radio: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            controls: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            waiting: Default::default(),
            work: Work::new(
                staging
                    .map(|path| Transport::attach(path, uid, epoch.get()))
                    .transpose()
                    .map_err(|_| "staging unavailable")?,
            ),
            pending: HashMap::new(),
            sent_states: Default::default(),
            operators: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            facility: Default::default(),
            calls: Default::default(),
            radio_updates: Default::default(),
            mixer: Default::default(),
            data: None,
            #[cfg(not(feature = "guest"))]
            _nm_watch: None,
            projections: [None; 2],
            mms: Default::default(),
            #[cfg(not(feature = "guest"))]
            modes: policy
                .filter(|p| p.profile.mode_read)
                .map(|_| crate::modes::Controller::default()),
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
    pub fn enable_voice_fixture(&mut self) -> Result<()> {
        if self.policy.is_some() {
            return Err("unsupported profile".into());
        }
        self.work
            .enable_voice_fixture()
            .map_err(|_| "private datagram required".into())
    }

    fn methods(&self) -> fn(&str) -> &'static [Method] {
        #[cfg(not(feature = "service"))]
        if self.work.voice_fixture.is_some() {
            return |iface| {
                if iface == EXT {
                    &[
                        ("GetSnapshot", "", "u a{o(outu)} a{o(utb)}"),
                        ("VoiceOperations", "", "(uu)"),
                        ("Invoke", "o t o s av", "av"),
                    ]
                } else {
                    methods(iface)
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
                (Some(EXT), Some("GetSnapshot"))
                    | (Some(VOICE), Some("ListCalls"))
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
                }
            } else {
                self.initial_snapshot = None;
            }
        }
        result
    }

    fn update_lines(&mut self, input: crate::source::Publication, notify: bool) -> Result<()> {
        #[cfg(not(all(feature = "service", not(feature = "guest"))))]
        let (lines, tray) = input.split();
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let (lines, tray) = { input.split() };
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
        if !projection_due(
            &previous,
            &lines,
            primary_changed,
            self.priming,
            self.data.is_some(),
        ) {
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
                    data.interrupt(&mut self.work, prior.owner)
                        .map_err(|_| "data withdrawal")?;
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
            #[cfg(not(feature = "guest"))]
            self.sims
                .update(self.backend.line(slot), lines[i])
                .map_err(|_| "SIM registration")?;
            if fresh && self.backend.line(slot).state.unlocked() {
                if let Some(data) = &mut self.data {
                    data.bind(&mut self.work, self.backend.line(slot).owner)
                        .map_err(|_| "data binding")?;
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
        let previous_modes = self.modes.as_ref().map(|m| m.values());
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
                    return Err("unconfirmed data snapshot".into());
                }
            }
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
            if let Some(values) = previous_modes {
                self.announce_modes(values, replaced)?;
            }
            // Locked-to-locked transitions revoke internal generations but
            // do not announce a change to an already absent Authority1 row.
            if binding_changed {
                self.send(signal(ROOT, EXT, "Changed"))?;
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "guest"))]
    fn announce_modes(&self, before: crate::modes::Values, replaced: [bool; 2]) -> Result<()> {
        let Some(modes) = &self.modes else {
            return Ok(());
        };
        let now = modes.values();
        for slot in Slot::ALL {
            let i = slot as usize;
            if !replaced[i] && before[i] != now[i] && self.radios[i].is_some() {
                self.send(signal(&modem(slot), PROPS, "PropertiesChanged").append3(
                    MODEM,
                    properties! {"CurrentModes"=>now[i]},
                    Vec::<String>::new(),
                ))?;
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

    fn managed(&self) -> Managed {
        let out = self
            .visible()
            .map(|(slot, info)| (modem(slot), self.project(slot, info)))
            .collect();
        #[cfg(not(feature = "guest"))]
        let out = {
            let mut out = out;
            self.add_tray_modem(&mut out);
            out
        };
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
        if path == ROOT {
            let mut fields = root();
            if let Some(controller) = self.work.audio.as_ref() {
                fields.insert(AUDIO.into(), audio_fields(controller.properties()));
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
            self.authority_request(request, &*member != "GetSnapshot")?;
        }
        let ret = request.method_return();
        match (&*iface, &*member) {
            (SIM, _) => Err(self.sim_call(request, &path, &member)),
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

    pub fn wait(&self) -> Duration {
        let upper = Duration::from_millis(if self.pending.is_empty() { 150 } else { 12 });
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let upper = if self.controls_busy() {
            upper.min(Duration::from_millis(30))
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
    /// How long a turn can be left out while the modem reports nothing. None
    /// whenever a request, a call, a message or any transition is open.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn rest(&self) -> Option<Duration> {
        if !self.pending.is_empty()
            || self.initial_snapshot.is_some()
            || self.controls_busy()
            || self.waiting.busy()
            || self.deferred != 0
            || self.ims_deferred != 0
            // A registered VoLTE client is the normal state of an idle
            // phone. Before, it kept all seven turns per second.
            || !self.work.profile_resting(&self.backend)
            || !self
                .modes
                .as_ref()
                .is_none_or(crate::modes::Controller::idle)
            || !self.work.incoming.as_ref().is_none_or(|rx| rx.resting())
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
            .chain(self.live.rest_deadline())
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

    pub fn poll(&mut self, source: &mut crate::source::Source) -> Result<()> {
        if let Some(policy) = self.policy.filter(|_| !self.pending.is_empty()) {
            policy.current(self.connection)?;
        }
        if self.work.enabled() {
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if self.work.profile_idle(&self.backend)
                && self.data.as_mut().is_some_and(|d| d.renewal_due())
            {
                crate::note("SIM2 line renewed");
                source.renew_second();
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.radio_scan(source)?;
            #[cfg(any(not(feature = "service"), feature = "guest"))]
            self.work.scan().map_err(|_| "event snapshot")?;
            for _ in 0..32 {
                let Some(event) = self.work.next_event().map_err(|_| "transport")? else {
                    break;
                };
                self.confirm_transport_owner()?;
                // Never let a late response to the old card complete a
                // request after a hotplug between periodic samples.
                self.update(
                    source.publication().map_err(|_| "source epoch ended")?,
                    true,
                )?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if event.tag == 0
                    && matches!(event.sec, Some(crate::transport::SecFrame::Other))
                    && event.command == 0x8001
                    && event.kind == 2
                    && !event.data.is_empty()
                    && self.authority_binding(event.owner.slot) == Some(event.owner)
                {
                    self.live.sec(&event);
                }
                self.work
                    .event(&mut self.backend, event)
                    .map_err(|_| "invalid event")?;
            }
            #[cfg(not(feature = "guest"))]
            if !self.pending.is_empty()
                || !self.ims.idle(&self.work)
                || !self.work.profile_idle(&self.backend)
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
                                let owner = self.backend.line(slot).owner;
                                self.sims.published(owner) && !self.ims.holds(owner)
                            }),
                    );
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
                        return Err("data event".into());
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
                let deferred = self.ims_turn(source, |live, turn| match live.poll(turn) {
                    Ok(()) => Ok(None),
                    Err(e @ (Error::InProgress | Error::Stale | Error::WrongState)) => Ok(Some(e)),
                    Err(e) => Err(e),
                })?;
                match deferred {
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
                    let before = modes.values();
                    modes.poll(
                        crate::modes::Context {
                            bus: self.connection,
                            policy: self.policy.ok_or("mode owner")?,
                            backend: &self.backend,
                            source,
                            lines: self.radios,
                            data,
                        },
                        &mut self.work,
                    )?;
                    self.announce_modes(before, [false; 2])?;
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.connect_turn()?;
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
        action(
            &mut self.live,
            ims_live::Turn {
                policy: self.policy.ok_or("IMS owner")?,
                bus: self.connection,
                source,
                lines: self.radios,
                bindings,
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

    fn perform(&mut self, m: Message) -> Result<()> {
        match self.dispatch(&m) {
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

    pub fn accept(&mut self, m: Message) -> Result<()> {
        if m.msg_type() != MessageType::MethodCall {
            if let Some(audio) = &mut self.work.audio {
                audio.headset_reply(self.connection, &m);
            }
            if let Some(data) = &mut self.data {
                data.dispatch(&mut self.work, self.connection, &m)
                    .map_err(|_| "NM event")?;
                self.publish()?;
            }
            return Ok(());
        }
        if m.get_no_reply() {
            return Ok(());
        }
        if let Some(reply) = self.confirm_retirement(&m) {
            return self.send(reply);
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
        if Self::mutating(&m) && m.interface().as_deref() != Some(AUDIO) {
            return self.perform(m);
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if m.interface().as_deref() == Some(SIM) && self.policy.is_some() {
            return match self.sim_request(&m) {
                Ok(None) => Ok(()),
                Ok(Some(reply)) => self.send(reply),
                Err(error) => self.send(error.to_message(&m)),
            };
        }
        let reply = self.reply(&m).unwrap_or_else(|e| e.to_message(&m));
        if m.interface().as_deref() == Some(AUDIO) {
            self.publish()?;
        }
        self.send(reply)
    }
}
