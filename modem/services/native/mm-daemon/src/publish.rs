//! Translate a committed backend batch into standard MM signals and replies.
use super::*;
use crate::{
    api::{child, per_sim::call_signal},
    engine::Admission,
};
use a22x_telephony::{
    backend::{CallState, Change, Direction, Id, Object, Reason, State},
    subscription::Service,
};
use std::collections::{BTreeMap, BTreeSet};

// MM_SMS_STORAGE_ME. Only the durable local inbox occupies this
// storage. An outgoing draft and a read-only replay have no storage.
use super::sms_publication::STORAGE_ME;

#[cfg(test)]
#[path = "publish_read_tests.rs"]
mod read_tests;
#[cfg(test)]
#[path = "publish_update_tests.rs"]
mod update_tests;
#[cfg(test)]
#[path = "publish_voice_tests.rs"]
mod voice_tests;

fn changed(path: &str, interface: &str, fields: Props) -> Message {
    signal(path, PROPS, "PropertiesChanged").append3(interface, fields, Vec::<String>::new())
}

// Output only. A supplementary display cannot authorize a bearer, IMS
// registration, voice operation or subscription change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Network {
    pub(super) state: i32,
    pub(super) registration: u32,
    pub(super) access: u32,
}

// One public projection per binding. Keep only the values, never an address,
// a subscription identifier, a child list or a previous owner's dictionary.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct RadioFields {
    pub(super) network: Network,
    unlock: u32,
    quality: (u32, bool),
    packet: u32,
    mask: u32,
    connected: bool,
    mms: bool,
}

impl RadioFields {
    pub(super) fn base(radio: Radio, state: i32) -> Self {
        Self {
            network: Network {
                state,
                registration: radio.registration,
                access: radio.access,
            },
            unlock: radio.unlock,
            quality: radio.quality,
            packet: radio.packet,
            mask: 0,
            connected: false,
            mms: false,
        }
    }

    pub(super) fn delta(self, previous: Self) -> RadioChange {
        fn change<T: dbus::arg::RefArg + PartialEq + 'static>(
            fields: &mut Props,
            name: &str,
            old: T,
            new: T,
        ) {
            if old != new {
                fields.insert(name.into(), value(new));
            }
        }
        let mut delta = RadioChange::default();
        let (old, new) = (previous.network, self.network);
        if old.state != new.state {
            delta.modem.insert("State".into(), value(new.state));
            delta.state = Some((old.state, new.state));
        }
        change(
            &mut delta.modem,
            "AccessTechnologies",
            old.access,
            new.access,
        );
        change(
            &mut delta.modem,
            "SignalQuality",
            previous.quality,
            self.quality,
        );
        change(
            &mut delta.modem,
            "UnlockRequired",
            previous.unlock,
            self.unlock,
        );
        change(
            &mut delta.reg,
            "RegistrationState",
            old.registration,
            new.registration,
        );
        change(
            &mut delta.reg,
            "PacketServiceState",
            previous.packet,
            self.packet,
        );
        change(
            &mut delta.reg,
            "EnabledFacilityLocks",
            previous.mask,
            self.mask,
        );
        delta
    }
}

#[derive(Default)]
pub(super) struct RadioChange {
    modem: Props,
    reg: Props,
    state: Option<(i32, i32)>,
}

impl RadioChange {
    pub(super) fn project(self, out: &mut Interfaces) {
        for (interface, values) in [(MODEM, self.modem), (REG, self.reg)] {
            if !values.is_empty() {
                if let Some(fields) = out.get_mut(interface) {
                    fields.extend(values);
                }
            }
        }
    }

    pub(super) fn emit(
        self,
        slot: Slot,
        visible: bool,
        mut send: impl FnMut(Message) -> Result<()>,
    ) -> Result<()> {
        if !visible {
            return Ok(());
        }
        for (interface, fields) in [(MODEM, self.modem), (REG, self.reg)] {
            if !fields.is_empty() {
                send(changed(&modem(slot), interface, fields))?;
            }
        }
        if let Some((old, new)) = self.state {
            send(signal(&modem(slot), MODEM, "StateChanged").append3(old, new, 0u32))?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct RadioUpdates([Option<(Binding, RadioFields)>; 2]);

impl RadioUpdates {
    // Commit even while hidden. InterfacesAdded carries a complete snapshot
    // on export and rebind, so deltas never cross either boundary.
    pub(super) fn update(
        &mut self,
        slot: Slot,
        next: Option<(Binding, RadioFields)>,
    ) -> RadioChange {
        let next = next.filter(|(owner, _)| owner.slot == slot && owner.generation != 0);
        let previous = std::mem::replace(&mut self.0[slot as usize], next);
        let (Some((prior, old)), Some((owner, new))) = (previous, next) else {
            return RadioChange::default();
        };
        if prior != owner || old == new {
            return RadioChange::default();
        }
        let mut delta = new.delta(old);
        // The MMS publisher already carries the complete list and limits
        // on its own activation or withdrawal. An address refresh by itself
        // cannot change the path list of either type of bearer.
        if old.connected != new.connected && old.mms == new.mms {
            let paths =
                crate::bearers::paths(slot, new.connected, new.mms && new.network.state == 11);
            delta.modem.insert("Bearers".into(), value(paths));
        }
        delta
    }
}

// Audio lives at the root and is shared by the two modems. A change to
// one switch does not invalidate the other read-only properties.
fn audio_delta(before: a22x_audio_core::Properties, after: a22x_audio_core::Properties) -> Props {
    let mut fields = Props::new();
    for (name, old, new) in [
        ("Speaker", before.speaker, after.speaker),
        ("Mute", before.mute, after.mute),
        (
            "BluetoothRequested",
            before.bluetooth_requested,
            after.bluetooth_requested,
        ),
        (
            "BluetoothActive",
            before.bluetooth_active,
            after.bluetooth_active,
        ),
        (
            "BluetoothBlocked",
            before.bluetooth_blocked,
            after.bluetooth_blocked,
        ),
    ] {
        if old != new {
            fields.insert(name.into(), value(new));
        }
    }
    fields
}

fn read_properties(
    request: &Message,
    methods: fn(&str) -> &'static [Method],
    visible: impl FnOnce(Slot) -> bool,
    fields: impl FnOnce(ServiceRead<'_>) -> Option<Props>,
) -> Option<Reply> {
    let read = ServiceRead::target(request)?;
    if !visible(read.slot) {
        return None;
    }
    let member = read.member();
    if let Err(error) = validate_with(request, PROPS, member, methods) {
        return Some(Err(error));
    }
    let fields = fields(read)?;
    Some(mm_properties::property(
        request,
        member,
        Interfaces::from([(read.interface.into(), fields)]),
    ))
}

// Reads of the parent modem and registration never need to enumerate
// calls or inspect an inbox. A tray-only modem still uses discover().
fn read_modem(
    request: &Message,
    methods: fn(&str) -> &'static [Method],
    visible: impl FnOnce(Slot) -> Option<Radio>,
    project: impl FnOnce(Slot, Radio) -> Interfaces,
) -> Option<Reply> {
    if request.msg_type() != MessageType::MethodCall
        || request.interface().as_deref() != Some(PROPS)
        || !matches!(request.read1::<&str>().ok()?, MODEM | REG | SIMPLE)
    {
        return None;
    }
    let member = request.member()?;
    if !matches!(&*member, "Get" | "GetAll") {
        return None;
    }
    let path = request.path()?;
    let slot = Slot::ALL.into_iter().find(|&slot| path == modem(slot))?;
    let radio = visible(slot)?;
    if let Err(error) = validate_with(request, PROPS, &member, methods) {
        return Some(Err(error));
    }
    Some(mm_properties::property(
        request,
        &member,
        project(slot, radio),
    ))
}

/// Kept only for one replacement. No property map or child data from
/// the old owner survives the point where its binding changes.
pub(super) struct Departure {
    pub(super) names: Vec<String>,
    #[cfg(not(feature = "guest"))]
    pub(super) state: Option<i32>,
}

impl Departure {
    pub(super) fn capture(fields: Interfaces) -> Self {
        #[cfg(not(feature = "guest"))]
        let state = fields
            .get(MODEM)
            .and_then(|p| p.get("State"))
            .and_then(|v| v.0.as_i64())
            .and_then(|n| n.try_into().ok());
        let mut names: Vec<_> = fields.into_keys().collect();
        names.sort_unstable();
        Self {
            names,
            #[cfg(not(feature = "guest"))]
            state,
        }
    }

    fn for_change(
        old: Option<Radio>,
        next: Option<Radio>,
        project: impl FnOnce(Radio) -> Interfaces,
    ) -> Option<Self> {
        let previous = old?;
        if next.is_some_and(|r| r.owner == previous.owner) {
            return None;
        }
        Some(Self::capture(project(previous)))
    }
}

fn replacement_signals(
    slot: Slot,
    departing: Option<Departure>,
    added: Option<Interfaces>,
) -> Vec<Message> {
    let mut messages = Vec::with_capacity(2);
    if let Some(old) = departing {
        messages.push(signal(ROOT, OM, "InterfacesRemoved").append2(modem(slot), old.names));
    }
    if let Some(current) = added {
        messages.push(signal(ROOT, OM, "InterfacesAdded").append2(modem(slot), current));
    }
    messages
}

fn authority_signal(
    parent_will_notify: bool,
    grant_changed: bool,
    fields_changed: bool,
    current: [u64; 2],
) -> Option<Message> {
    (!parent_will_notify && (grant_changed || fields_changed && current != [0; 2]))
        .then(|| signal(ROOT, EXT, "Changed"))
}

fn ussd_fields(service: &a22x_ussd_service::State, slot: Slot) -> Props {
    let p = service.properties(slot);
    properties! {"State"=>p.state.mm(),"NetworkRequest"=>p.network_request.clone(),"NetworkNotification"=>p.network_notification.clone()}
}

fn ussd_delta(
    slot: Slot,
    current: Option<Binding>,
    replaced: bool,
    changes: a22x_ussd_service::Changed,
    fields: impl FnOnce() -> Props,
) -> Option<Message> {
    // A replacement is published with its own full properties. Never
    // project a deferred USSD delta onto that new parent.
    if replaced
        || changes == Default::default()
        || !current.is_some_and(|b| b.slot == slot && b.generation != 0)
    {
        return None;
    }
    let mut fields = fields();
    fields.retain(|name, _| match name.as_str() {
        "State" => changes.state,
        "NetworkRequest" => changes.network_request,
        "NetworkNotification" => changes.network_notification,
        _ => false,
    });
    (!fields.is_empty()).then(|| changed(&modem(slot), USSD, fields))
}

fn call_path(id: Id) -> ObjectPath {
    child(id, State::Call(CallState::Draft, Reason::None))
}

// Scope the read-only inbox witness to one projection. The receive loop
// owns refresh, withdrawal and all I/O. A read may only inspect committed
// objects, and a failed check must not suppress a local outgoing draft.
#[derive(Default)]
pub(super) struct InboxView([std::cell::OnceCell<(Binding, bool)>; 2]);

impl InboxView {
    fn for_list(service: Service, owner: Binding, verify: impl FnOnce() -> bool) -> Self {
        let view = Self::default();
        if service == Service::Messaging {
            // Validate before reading Messages even if this slot is empty.
            view.valid(owner, verify);
        }
        view
    }

    fn valid(&self, owner: Binding, verify: impl FnOnce() -> bool) -> bool {
        let seen = self.0[owner.slot as usize].get_or_init(|| (owner, verify()));
        *seen == (owner, true)
    }

    fn permits(&self, object: &Object, owns: bool, verify: impl FnOnce() -> bool) -> bool {
        object.direction == Direction::Outgoing || (owns && self.valid(object.owner, verify))
    }
}

// DeleteCall can hide an IMS leg before the backend retires it. Compare the
// public list at each commit, including commits with no backend events.
// Both signal baselines expire with the exported path and its SIM generation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct CallSignals {
    added: bool,
    can_hold: bool,
}

#[derive(Default)]
struct CallList {
    owner: Option<Binding>,
    ids: BTreeMap<Id, CallSignals>,
}

#[derive(Default)]
pub(super) struct PublishedCalls([CallList; 2]);

impl PublishedCalls {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(|list| list.ids.is_empty())
    }

    fn sync(
        &mut self,
        slot: Slot,
        current: Option<Binding>,
        visible: impl Iterator<Item = (Binding, Id)>,
    ) -> Vec<Message> {
        let list = &mut self.0[slot as usize];
        let current = current.filter(|b| b.slot == slot && b.generation != 0);
        let prior = list.owner;
        if prior != current {
            list.ids.clear();
            list.owner = current;
        }
        let Some(owner) = current else {
            return vec![];
        };
        let next: BTreeMap<_, _> = visible
            .filter_map(|(binding, id)| (binding == owner).then_some(id))
            .map(|id| (id, list.ids.get(&id).copied().unwrap_or_default()))
            .collect();
        if next == list.ids {
            return vec![];
        }
        let path = modem(slot);
        let paths = next.keys().copied().map(call_path).collect::<Vec<_>>();
        let mut messages = vec![changed(&path, VOICE, properties! {"Calls"=>paths})];
        if let Some(retired) = prior {
            for id in list.ids.keys().filter(|id| !next.contains_key(id)) {
                messages.extend(call_signal(current, retired, true, call_path(*id)));
            }
        }
        list.ids = next;
        messages
    }

    fn contains(&self, owner: Binding, id: Id) -> bool {
        let list = &self.0[owner.slot as usize];
        list.owner == Some(owner) && list.ids.contains_key(&id)
    }

    fn hold(&mut self, owner: Binding, id: Id, allowed: bool) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        let prior = std::mem::replace(&mut flags.can_hold, allowed);
        if prior == allowed {
            return None;
        }
        hold_changed(&call_path(id), prior, allowed)
    }

    // A confirmed CS release may retire a previously exported object in
    // the same commit as its last state. Deliver those transitions before
    // CallDeleted. Hidden IMS legs have already left this list.
    fn before_removal(
        &mut self,
        current: Option<Binding>,
        backend: &Backend,
        events: &[Change],
    ) -> Vec<Message> {
        let mut out = vec![];
        for &event in events {
            if let Change::State {
                id,
                owner,
                old: State::Call(old, prior),
                new: State::Call(new, reason),
            } = event
            {
                if current == Some(owner) && backend.object(id).is_err() {
                    out.extend(
                        self.transition(owner, id, (old, prior), (new, reason))
                            .into_iter()
                            .flatten(),
                    );
                }
            }
        }
        out
    }

    fn transition(
        &mut self,
        owner: Binding,
        id: Id,
        old: (CallState, Reason),
        new: (CallState, Reason),
    ) -> [Option<Message>; 3] {
        let fields = call_delta(old, new);
        if fields.is_empty() || !self.contains(owner, id) {
            return [None, None, None];
        }
        let path = call_path(id);
        let clear = if new.0 == CallState::Ended {
            self.hold(owner, id, false)
        } else {
            None
        };
        let state = (old.0 != new.0).then(|| {
            signal(&path, CALL, "StateChanged").append3(old.0.mm(), new.0.mm(), new.1 as u32)
        });
        [clear, Some(changed(&path, CALL, fields)), state]
    }

    fn announce(
        &mut self,
        backend: &Backend,
        voice: &a22x_voice_service::Service,
        id: Id,
    ) -> Option<Message> {
        let owner = backend.object(id).ok()?.owner;
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        if flags.added {
            return None;
        }
        let message = call_added(backend, voice, list.owner, id)?;
        flags.added = true;
        Some(message)
    }
}

// The backend already committed both values. Compute the delta even for a
// hidden object. Visibility controls delivery only, as in Modemd.update.
fn call_delta(old: (CallState, Reason), new: (CallState, Reason)) -> Props {
    let mut fields = Props::new();
    if old.0 != new.0 {
        fields.insert("State".into(), value(new.0.mm()));
    }
    if old.1 != new.1 {
        fields.insert("StateReason".into(), value(new.1 as i32));
    }
    fields
}

// The backend deliberately retains the generic end for MT and established
// calls. Only the exact retained worker view can refine that property.
fn terminal_reason(
    backend: &Backend,
    voice: &a22x_voice_service::Service,
    object: &Object,
    fields: &mut Props,
) {
    if object.state == State::Call(CallState::Ended, Reason::Ended)
        && voice
            .view(backend, object.owner, object.id)
            .is_ok_and(|v| v.state == CallState::Ended && v.reason == Reason::Declined)
    {
        fields.insert("StateReason".into(), value(Reason::Declined as i32));
    }
}

// A queued announcement can outlive a short incoming call. Its terminal
// object stays visible for StateChanged, GetAll and DeleteCall.
fn call_added(
    backend: &Backend,
    voice: &a22x_voice_service::Service,
    current: Option<Binding>,
    id: Id,
) -> Option<Message> {
    let o = backend.object(id).ok()?;
    let State::Call(phase, _) = o.state else {
        return None;
    };
    if phase == CallState::Ended || !voice.visible(backend, o.owner, id) {
        return None;
    }
    call_signal(current, o.owner, false, child(id, o.state))
}

impl Manager<'_> {
    /// Capture the previous advertised interfaces before interrupt(),
    /// backend withdrawal or a bind can make the old view unobservable.
    pub(super) fn departing_modems(&self, next: &Lines) -> [Option<Departure>; 2] {
        Slot::ALL.map(|slot| {
            Departure::for_change(
                self.published_radio(slot),
                next[slot as usize],
                |previous| self.project(slot, previous),
            )
        })
    }

    pub(super) fn announce_replacement(
        &self,
        slot: Slot,
        departing: Option<Departure>,
        new: Option<Radio>,
    ) -> Result<()> {
        let current = new
            .filter(|r| self.published_radio(slot) == Some(*r))
            .map(|r| self.project(slot, r));
        for message in replacement_signals(slot, departing, current) {
            self.send(message)?;
        }
        Ok(())
    }

    fn inbox_current(&self, owner: Binding) -> bool {
        self.work
            .incoming
            .as_ref()
            .is_none_or(|rx| rx.inbox.snapshot(&self.backend, owner).is_ok())
    }

    pub(super) fn inbox_visible(&self, object: &Object, view: &InboxView) -> bool {
        self.work.incoming.as_ref().is_none_or(|rx| {
            view.permits(object, rx.inbox.owns(object.id), || {
                self.inbox_current(object.owner)
            })
        })
    }

    fn paths(&self, slot: Slot, service: Service) -> Vec<ObjectPath> {
        let owner = self.backend.line(slot).owner;
        let view = InboxView::for_list(service, owner, || self.inbox_current(owner));
        self.backend
            .objects()
            .filter(|o| {
                o.owner == owner && o.state.service() == service && self.published_in(o, &view)
            })
            .map(|o| child(o.id, o.state))
            .collect()
    }

    fn voice_props(&self, slot: Slot, key: Option<&str>) -> Option<Props> {
        self.work.voice_ready.then(|| {
            voice_fields(
                self.work.voice.call_management(self.work.cs_multi),
                key,
                || self.paths(slot, Service::Voice),
            )
        })
    }

    fn messaging_props(&self, slot: Slot, key: Option<&str>) -> Props {
        messaging_fields(
            self.work.incoming.is_some().then_some(STORAGE_ME),
            key,
            || self.paths(slot, Service::Messaging),
        )
    }

    /// Resolve Get and GetAll against the very same registration and
    /// projection as InterfacesAdded. A missing modem falls through to
    /// normal discovery (including the primary tray-only projection).
    pub(super) fn service_properties(&self, request: &Message) -> Option<Reply> {
        if let Some(reply) = read_modem(
            request,
            self.methods(),
            |slot| self.published_radio(slot),
            |slot, radio| self.projection(slot, radio, false),
        ) {
            return Some(reply);
        }
        read_properties(
            request,
            self.methods(),
            |slot| {
                self.work.enabled()
                    && self
                        .published_radio(slot)
                        .is_some_and(|r| r.status.unlocked())
            },
            |read| match read.interface {
                VOICE => self.voice_props(read.slot, read.key),
                MESSAGING => Some(self.messaging_props(read.slot, read.key)),
                USSD => Some(ussd_fields(&self.work.ussd, read.slot)),
                _ => None,
            },
        )
    }

    fn radio_fields(&self, slot: Slot, radio: Radio, state: i32) -> RadioFields {
        let mut fields = RadioFields::base(radio, state);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if slot == Slot::Two {
            fields.network = self.facility.network(radio, state);
            fields.mask = self.facility.mask(radio);
        }
        // Same enabled-state rule as per_sim::overlay.
        if slot == Slot::Two
            && self.work.enabled()
            && radio.status.unlocked()
            && fields.network.state == 0
            && radio.unlock == 1
        {
            fields.network.state = 6;
        }
        fields
    }

    fn announce_radio(&mut self) -> Result<()> {
        for slot in Slot::ALL {
            let current = self.radios[slot as usize].map(|radio| {
                let owner = self.backend.line(slot).owner;
                let data = self.projections[slot as usize].filter(|view| view.owner == owner);
                let state = data.map_or_else(|| radio.state(), |v| v.state);
                let mut fields = self.radio_fields(slot, radio, state);
                fields.connected = data.is_some_and(|v| v.config.connected());
                fields.mms = slot == Slot::One && self.mms.owner() == Some(owner);
                (owner, fields)
            });
            let visible = self.published_radio(slot).is_some();
            self.radio_updates
                .update(slot, current)
                .emit(slot, visible, |message| self.send(message))?;
        }
        Ok(())
    }

    pub(super) fn project(&self, slot: Slot, radio: Radio) -> Interfaces {
        self.projection(slot, radio, true)
    }

    fn projection(&self, slot: Slot, radio: Radio, services: bool) -> Interfaces {
        let mut out = device(slot, radio);
        self.operator_modem(slot, radio, &mut out);
        #[cfg(not(feature = "guest"))]
        self.cb_project(slot, radio, &mut out);
        let data = self.data_view(slot);
        if let Some(view) = data {
            view.modem(&mut out)
        }
        let state = data.map_or_else(|| radio.state(), |v| v.state);
        let projected = self.radio_fields(slot, radio, state);
        let raw = RadioFields::base(radio, state);
        if projected != raw {
            projected.delta(raw).project(&mut out);
        }
        if slot == Slot::One {
            self.mms_project(&mut out);
        }
        #[cfg(not(feature = "guest"))]
        if let (Some(modes), Some(fields)) = (&self.modes, out.get_mut(MODEM)) {
            fields.insert("CurrentModes".into(), value(modes.values()[slot as usize]));
            if radio.status.unlocked() {
                if let Ok(view) = a22x_radio_core::modes::Modes::new(self.backend.line(slot).owner)
                {
                    fields.insert("SupportedModes".into(), value(view.supported()));
                }
            }
        }
        if self.work.enabled() && radio.status.unlocked() {
            if services {
                api::per_sim::overlay(
                    slot,
                    &mut out,
                    self.voice_props(slot, None),
                    self.messaging_props(slot, None),
                    ussd_fields(&self.work.ussd, slot),
                );
            } else {
                // Preserve the same SIM2 Plugin and state overrides, with
                // no evaluation of unrelated service data.
                api::per_sim::overlay(slot, &mut out, None, Props::new(), Props::new());
            }
        }
        out
    }

    pub(super) fn children(&self) -> Children {
        // Retirement must see all pending work, including objects whose
        // original Authority1 grants have been revoked.
        self.children_with(|o| Some(o.owner.generation))
    }

    pub(super) fn children_with(&self, epoch: impl Fn(&Object) -> Option<u64>) -> Children {
        let view = InboxView::default();
        self.backend
            .objects()
            .filter_map(|o| {
                let owner = o.owner;
                if !self.published_in(o, &view) {
                    return None;
                }
                let pending = match o.state {
                    State::Call(phase, _) => {
                        phase != CallState::Ended && self.work.call_pending(owner, o.id)
                    }
                    State::Sms(state) => {
                        // A backend submission may outlive its local queue entry.
                        state == a22x_telephony::backend::SmsState::Sending
                            || self.work.sms.pending(o.id)
                            || self.work.incoming.as_ref().is_some_and(|r| r.pending(o.id))
                    }
                };
                Some((
                    child(o.id, o.state),
                    (owner.slot.number().into(), epoch(o)?, pending),
                ))
            })
            .collect()
    }

    pub(super) fn object_view(&self, object: &Object) -> Interfaces {
        let (interface, mut fields) = mm_child(object);
        if let State::Call(phase, _) = object.state {
            terminal_reason(&self.backend, &self.work.voice, object, &mut fields);
            fields.insert(
                CAN_HOLD.into(),
                value(hold_value(phase, || {
                    self.work.hold_available(&self.backend, object.id)
                })),
            );
        }
        if let State::Sms(initial) = object.state {
            let stored = self
                .work
                .incoming
                .as_ref()
                .filter(|rx| rx.inbox.owns(object.id))
                .map(|rx| sms_publication::Stored {
                    timestamp: rx.inbox.timestamp(object.id),
                    data: rx.inbox.data(object.id),
                });
            let actual = self
                .work
                .sms
                .state(&self.backend, object.id)
                .unwrap_or(initial);
            sms_publication::project(&mut fields, object.direction, actual, stored);
        }
        Interfaces::from([(interface.into(), fields)])
    }
    fn sync_calls(&mut self, slot: Slot, events: &[Change]) -> Result<bool> {
        let current = self
            .projected_binding(slot)
            .filter(|_| self.work.voice_ready && self.work.enabled());
        for message in self.calls.before_removal(current, &self.backend, events) {
            self.send(message)?;
        }
        let mut calls = std::mem::take(&mut self.calls);
        let messages = calls.sync(
            slot,
            current,
            self.backend.objects().filter_map(|o| {
                (Some(o.owner) == current
                    && matches!(o.state, State::Call(..))
                    && self.published_child(o))
                .then_some((o.owner, o.id))
            }),
        );
        self.calls = calls;
        let changed = !messages.is_empty();
        for message in messages {
            self.send(message)?;
        }
        Ok(changed)
    }

    fn sms_membership(&mut self, change: Change) -> Result<()> {
        let (owner, id, add) = match change {
            Change::Added {
                owner,
                id,
                direction,
                ..
            } => (owner, id, Some(direction)),
            Change::Removed { owner, id, .. } => (owner, id, None),
            _ => return Err("unexpected message change".into()),
        };
        let current = self.projected_binding(owner.slot);
        let paths = self.paths(owner.slot, Service::Messaging);
        if !self.message_event(change, current, &paths)? {
            return Ok(());
        }
        if let Some(signals) = self.sent_states.membership(current, owner, id, add, paths) {
            for message in signals {
                self.send(message)?;
            }
        }
        Ok(())
    }

    pub(super) fn publish(&mut self) -> Result<()> {
        self.publish_batch(false)
    }

    pub(super) fn publish_batch(&mut self, parent_will_notify: bool) -> Result<()> {
        self.flush_mms_reset()?;
        // A data poll can change radio availability without any SIM event.
        // update() may have committed the pair already in this same turn.
        let grant_changed = self.refresh_authority()?;
        #[cfg(not(feature = "guest"))]
        self.cb_publish()?;
        self.announce_data()?;
        self.announce_mms()?;
        self.announce_radio()?;
        self.work.audio_sync(&self.backend).map_err(|_| "audio")?;
        if let Some(controller) = &self.work.audio {
            let p = controller.properties();
            if p != self.mixer {
                self.send(changed(ROOT, AUDIO, audio_delta(self.mixer, p)))?;
                self.mixer = p;
            }
        }
        let events: Vec<_> = self.backend.drain().collect();
        let mut authority = std::mem::take(&mut self.work.authority_changed);
        authority |= self.rights_changed();
        let mut replaced = [false; 2];
        let mut messages = BTreeSet::new();
        for slot in Slot::ALL {
            authority |= self.sync_calls(slot, &events)?;
        }
        let mut numbers = BTreeSet::new();
        self.check_message_batch(&events)?;
        for change in events {
            if let Change::Line { old, new } = change {
                replaced[new.owner.slot as usize] |= old.owner != new.owner;
                continue;
            }
            // Membership was committed above from the visible list. A
            // hidden leg retiring later can no longer change that list.
            if matches!(
                change,
                Change::Added {
                    state: State::Call(..),
                    ..
                } | Change::Removed {
                    state: State::Call(..),
                    ..
                }
            ) {
                continue;
            }
            // A card replacement retires its children before the new line
            // is exported. update() publishes one Changed after the parent
            // notifications. Do not send an earlier duplicate for removals
            // which already belong to an invisible generation.
            if !matches!(change, Change::Removed { owner, .. }
                if self.backend.line(owner.slot).owner != owner)
                && !matches!(change, Change::State { id, owner, new: State::Call(..), .. }
                    | Change::Number { id, owner } if !self.calls.contains(owner, id))
            {
                authority = true;
            }
            match change {
                Change::Line { .. } => (),
                Change::Added { .. } | Change::Removed { .. } => self.sms_membership(change)?,
                Change::Number { id, owner } => {
                    if self.calls.contains(owner, id) && numbers.insert(id) {
                        let object = self.backend.object(id).map_err(|_| "missing call")?;
                        self.send(changed(
                            &child(id, object.state),
                            CALL,
                            properties! {"Number"=>object.number.clone()},
                        ))?;
                    }
                }
                Change::State {
                    id,
                    old: State::Call(old, prior),
                    new: State::Call(new, reason),
                    owner,
                } => {
                    for message in self
                        .calls
                        .transition(owner, id, (old, prior), (new, reason))
                        .into_iter()
                        .flatten()
                    {
                        self.send(message)?;
                    }
                }
                Change::State {
                    id,
                    new: State::Sms(_),
                    ..
                } => {
                    messages.insert(id);
                }
                _ => return Err("unexpected state family".into()),
            }
        }
        if self.work.voice.call_management(self.work.cs_multi) {
            for object in self.backend.objects() {
                let State::Call(phase, _) = object.state else {
                    continue;
                };
                if !self.calls.contains(object.owner, object.id) {
                    continue;
                }
                let allowed =
                    hold_value(phase, || self.work.hold_available(&self.backend, object.id));
                if let Some(message) = self.calls.hold(object.owner, object.id, allowed) {
                    self.send(message)?;
                }
            }
        }
        for id in std::mem::take(&mut self.work.announce) {
            if let Some(message) = self.calls.announce(&self.backend, &self.work.voice, id) {
                self.send(message)?;
            }
        }
        // Queued senders reach SENDING before obtaining a backend ticket.
        // On expiry they can also return to UNKNOWN without such a ticket.
        if authority {
            messages.extend(
                self.backend
                    .objects()
                    .filter_map(|o| matches!(o.state, State::Sms(_)).then_some(o.id)),
            );
        }
        let view = InboxView::default();
        for id in messages {
            let Ok(o) = self.backend.object(id) else {
                continue;
            };
            if !self.published_in(o, &view) {
                continue;
            }
            let state = self
                .work
                .sms
                .state(&self.backend, id)
                .map_err(|_| "missing message")?;
            if let Some(message) = self.sent_states.status(o, state) {
                self.send(message)?;
            }
        }
        for slot in Slot::ALL {
            let changes = std::mem::take(&mut self.work.ussd_changed[slot as usize]);
            if changes == Default::default() {
                continue;
            }
            let current = self.projected_binding(slot).filter(|_| self.work.enabled());
            if let Some(message) =
                ussd_delta(slot, current, replaced[slot as usize], changes, || {
                    ussd_fields(&self.work.ussd, slot)
                })
            {
                self.send(message)?;
            }
        }
        if let Some(message) = authority_signal(
            parent_will_notify,
            grant_changed,
            authority,
            self.authority.generations(),
        ) {
            self.send(message)?;
        }
        for completion in std::mem::take(&mut self.work.completed) {
            // A setup failure before admission already returned its error.
            let Some(pending) = self.pending.remove(&completion.serial) else {
                continue;
            };
            let response = self.finish_reply(pending, completion)?;
            self.send(response)?;
        }
        Ok(())
    }

    pub(super) fn dispatch(
        &mut self,
        m: &Message,
    ) -> std::result::Result<(Binding, Admission), MethodErr> {
        let path = m.path().ok_or_else(invalid)?;
        let interface = m.interface().ok_or_else(invalid)?;
        let member = m.member().ok_or_else(invalid)?;
        let wrapped = &*interface == EXT;
        let (fields, _) = self.discover(&path)?;
        if !fields.contains_key(&*interface) {
            return Err(MethodErr::no_interface(&*interface));
        }
        validate_with(m, &interface, &member, self.methods())?;
        let approval = self.admit_dispatch(m).inspect_err(|_e| {
            #[cfg(not(test))]
            if crate::bearers::contains(&interface, &member) {
                eprintln!("a22x-modemd: data {member} refused at admission");
            }
        })?;
        if !self.work.enabled() {
            return Err(failure("Unsupported"));
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if (&*interface, &*member) == (MODEM, "Enable") {
            return self.radio_enable(m);
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if (&*interface, &*member) == (MODEM, "SetCurrentModes") {
            self.set_networks(m)?;
            let owner = self.backend.line(Slot::One).owner;
            return Ok((owner, Admission::Done(api::Response::Empty)));
        }
        #[cfg(not(feature = "service"))]
        if (&*interface, &*member) == (MODEM, "Enable") {
            if !self.work.adapter_fixture() || *path != *modem(Slot::One) {
                return Err(failure("Unsupported"));
            }
            if !self.pending.is_empty() || self.modes.is_some() {
                return Err(failure("InProgress"));
            }
            let enabled = m.read1::<bool>().map_err(|_| invalid())?;
            let policy = self.policy.ok_or_else(|| failure("Unsupported"))?;
            let data = self.data.as_mut().ok_or_else(|| failure("Unsupported"))?;
            data.refresh(&mut self.work, self.radios)
                .map_err(|e| failure(e.mm()))?;
            if !data.enable_idle() {
                return Err(failure("InProgress"));
            }
            policy
                .verify_writer(self.connection)
                .map_err(|_| failure("Aborted"))?;
            let owner = self.backend.line(Slot::One).owner;
            let result = self
                .work
                .enable_data(&self.backend, owner, enabled)
                .map_err(|e| failure(e.mm()))?;
            data.refresh(&mut self.work, self.radios)
                .map_err(|e| failure(e.mm()))?;
            return Ok((owner, result));
        }
        #[cfg(not(feature = "guest"))]
        if &*interface == cb_adapter::CELL {
            if &*member != "Delete" {
                return Err(failure("Unsupported"));
            }
            self.cb_delete(m)?;
            let owner = self.backend.line(Slot::One).owner;
            return Ok((owner, Admission::Done(api::Response::Empty)));
        }
        if crate::bearers::contains(&interface, &member) {
            self.mms_guard(&path, &interface, &member, m)
                .inspect_err(|_e| {
                    #[cfg(not(test))]
                    eprintln!("a22x-modemd: data {member} refused at mms ({_e:?})");
                })
                .map_err(|e| failure(e.mm()))?;
            let (slot, op) = crate::bearers::decode(&path, &interface, &member, m)
                .map_err(|e| failure(e.mm()))?;
            let owner = self.backend.line(slot).owner;
            let sender = m.sender().ok_or_else(invalid)?;
            let data = self.data.as_mut().ok_or_else(|| failure("Unsupported"))?;
            // Name the stage of every refused data request once per call.
            let refused = |stage: &str, e: a22x_telephony::Error| {
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: data {member} SIM{} refused at {stage} ({e:?})",
                    slot.number()
                );
                #[cfg(test)]
                let _ = stage;
                failure(e.mm())
            };
            data.refresh(&mut self.work, self.radios)
                .map_err(|e| refused("refresh", e))?;
            let serial = data
                .prepare(&mut self.work, owner, op, &sender)
                .map_err(|e| refused("prepare", e))?;
            return Ok((owner, Admission::Await(serial)));
        }
        let command = crate::api::decode_with_generation(
            &self.backend,
            &path,
            &interface,
            &member,
            m,
            #[cfg(not(feature = "service"))]
            self.work.voice_fixture.is_some(),
            |owner, epoch| self.authority_matches(owner, epoch),
        )
        .map_err(|e| failure(e.mm()))?;
        approval.verify(self, &command)?;
        self.check_request(&command, wrapped)
            .map_err(|e| failure(e.mm()))?;
        let owner = command.owner;
        let cs = self.radios[owner.slot as usize].is_some_and(|r| r.circuit);
        let result = self
            .work
            .perform(&mut self.backend, command, wrapped, cs)
            .map_err(|e| failure(e.mm()))?;
        Ok((owner, result))
    }
}

#[cfg(test)]
mod announcement_tests {
    use super::*;

    pub(super) fn incoming(slot: Slot) -> (Backend, Binding, Id) {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        backend
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        let id = backend.incoming_cs(owner, 1).unwrap().object();
        (backend, owner, id)
    }

    fn properties(msg: &Message, iface: &str) -> Props {
        assert_eq!(msg.interface().as_deref(), Some(PROPS));
        assert_eq!(msg.member().as_deref(), Some("PropertiesChanged"));
        let (actual, fields, invalid) = msg.read3::<String, Props, Vec<String>>().unwrap();
        assert_eq!(actual, iface);
        assert!(invalid.is_empty());
        fields
    }

    #[test]
    fn data_only_poll_signals_one_withdrawal_and_one_new_grant() {
        let mut authority = super::super::authority::View::default();
        let owners = [1, 4];
        authority.update(owners, Some(true), || 0).unwrap();
        for (radio, pending, parent, expected) in [
            (Some(true), false, false, false),
            (Some(false), true, false, true),
            (Some(false), true, false, false),
            (None, false, false, false),
            (Some(true), true, false, true),
            (Some(true), false, false, false),
            (Some(true), true, false, true),
            (Some(false), true, true, false),
            (Some(true), true, true, false),
        ] {
            let changed = authority.update(owners, radio, || 0).unwrap();
            let signal = authority_signal(parent, changed, pending, authority.generations());
            assert_eq!(signal.is_some(), expected);
            if let Some(message) = signal {
                assert_eq!(message.path().as_deref(), Some(ROOT));
                assert_eq!(message.interface().as_deref(), Some(EXT));
                assert_eq!(message.member().as_deref(), Some("Changed"));
                assert_eq!(message.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
            }
        }
        assert_eq!(authority.generations(), [3, 6]);
    }

    #[test]
    fn late_ussd_changes_do_not_cross_a_replaced_or_unexported_modem() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7,
            };
            let other = Binding {
                slot: if slot == Slot::One {
                    Slot::Two
                } else {
                    Slot::One
                },
                ..owner
            };
            let delta = || a22x_ussd_service::Changed {
                state: true,
                network_request: false,
                network_notification: true,
            };
            for (current, replaced) in [
                (Some(owner), true),
                (Some(other), false),
                (
                    Some(Binding {
                        generation: 0,
                        ..owner
                    }),
                    false,
                ),
                (None, false),
            ] {
                assert!(ussd_delta(slot, current, replaced, delta(), || panic!()).is_none());
            }
            assert!(
                ussd_delta(slot, Some(owner), false, Default::default(), || panic!()).is_none()
            );
            let message = ussd_delta(slot, Some(owner), false, delta(), || {
                properties! {
                    "State"=>1u32,
                    "NetworkRequest"=>String::new(),
                    "NetworkNotification"=>String::new()
                }
            })
            .unwrap();
            assert_eq!(message.path().unwrap(), modem(slot));
            let fields = properties(&message, USSD);
            assert_eq!(fields.len(), 2);
            assert_eq!(fields["State"].0.as_u64(), Some(1));
            assert_eq!(fields["NetworkNotification"].0.as_str(), Some(""));
        }
    }

    #[test]
    fn read_checks_the_inbox_once_and_keeps_drafts_when_received_rows_are_stale() {
        for slot in Slot::ALL {
            let (mut backend, owner, _) = incoming(slot);
            let seen = std::cell::Cell::new(0);
            let verify = |ok| {
                seen.set(seen.get() + 1);
                ok
            };
            let _ = InboxView::for_list(Service::Voice, owner, || verify(false));
            assert_eq!(seen.get(), 0);
            let _ = InboxView::for_list(Service::Messaging, owner, || verify(true));
            assert_eq!(seen.get(), 1);
            let incoming = backend
                .incoming(owner, 1, String::new(), Some("fixture".into()))
                .unwrap();
            let draft = backend
                .draft_sms(owner, "00001".into(), "fixture".into(), Default::default())
                .unwrap();
            let received = backend.object(incoming).unwrap();
            let local = backend.object(draft).unwrap();
            for (index, current) in [true, false, true].into_iter().enumerate() {
                let view = InboxView::for_list(Service::Messaging, owner, || verify(current));
                assert_eq!(seen.get(), index + 2);
                assert!(view.permits(local, false, || panic!("draft cannot belong to inbox")));
                assert_eq!(
                    view.permits(received, true, || panic!("snapshot already checked")),
                    current
                );
                assert!(!view.permits(received, false, || true));
                let next = Binding {
                    slot,
                    generation: owner.generation + 1,
                };
                assert!(!view.valid(next, || panic!("stale generation")));
            }
            let fresh = InboxView::default();
            assert!(!fresh.permits(received, true, || verify(false)));
            assert!(!fresh.permits(received, true, || panic!("retry in the same projection")));
            assert_eq!(seen.get(), 5);
        }
    }

    #[test]
    fn exported_handle_is_read_only_until_retired_on_its_own_slot() {
        for slot in Slot::ALL {
            let (mut backend, owner, id) = incoming(slot);
            let mut voice = a22x_voice_service::Service::new(false, false);
            voice.seed(owner, 0).unwrap();
            let mut calls = PublishedCalls::default();
            calls.sync(slot, Some(owner), std::iter::once((owner, id)));
            let registration = calls.announce(&backend, &voice, id).unwrap();
            let path = registration.read1::<ObjectPath>().unwrap();
            assert_ne!(id.raw(), 0);
            assert_eq!(path, call_path(id));
            let fields = || {
                let (name, props) = mm_child(backend.object(id).unwrap());
                Interfaces::from([(name.into(), props), (PROPS.into(), Props::new())])
            };
            let xml = describe(&fields(), &[], methods, signals);
            assert!(xml.contains(r#"<property name="State" type="i" access="read"/>"#));
            assert!(!xml.contains("access=\"readwrite\""));
            for operation in ["Get", "Set", "Get"] {
                let mut request = Message::new_method_call(MM, path.clone(), PROPS, operation)
                    .unwrap()
                    .append2(CALL, "State");
                if operation == "Set" {
                    request = request.append1(value(7i32));
                }
                request.set_serial(1);
                validate_with(&request, PROPS, operation, methods).unwrap();
                let result = mm_properties::property(&request, operation, fields());
                if operation == "Set" {
                    let mut denial = result.unwrap_err().to_message(&request);
                    assert_eq!(
                        denial.as_result().unwrap_err().name(),
                        Some("org.freedesktop.DBus.Error.PropertyReadOnly")
                    );
                } else {
                    assert_eq!(
                        result.unwrap().read1::<Value>().unwrap().0.as_i64(),
                        Some(3)
                    );
                }
            }
            backend
                .call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            backend.delete(owner, id).unwrap();
            assert!(backend.object(id).is_err());
            assert!(calls.announce(&backend, &voice, id).is_none());
            assert_eq!(calls.sync(slot, Some(owner), std::iter::empty()).len(), 2);
            assert!(!calls.contains(owner, id));
        }
    }

    #[test]
    fn hidden_leg_withdraws_once_before_its_late_terminal_event() {
        for slot in Slot::ALL {
            let (mut backend, owner, id) = incoming(slot);
            let mut voice = a22x_voice_service::Service::new(false, false);
            voice.seed(owner, 0).unwrap();
            let mut calls = PublishedCalls::default();
            let visible = || std::iter::once((owner, id));
            let hidden = || std::iter::empty();
            assert!(calls.announce(&backend, &voice, id).is_none());
            let added = calls.sync(slot, Some(owner), visible());
            assert_eq!(added.len(), 1);
            let fields = properties(&added[0], VOICE);
            assert_eq!(fields.len(), 1);
            assert_eq!(fields["Calls"].0.as_iter().unwrap().count(), 1);
            let announced = calls.announce(&backend, &voice, id).unwrap();
            assert_eq!(announced.path().unwrap(), modem(slot));
            assert_eq!(announced.read1::<ObjectPath>().unwrap(), call_path(id));
            assert!(calls.sync(slot, Some(owner), visible()).is_empty());
            assert!(calls.announce(&backend, &voice, id).is_none());

            let gone = calls.sync(slot, Some(owner), hidden());
            assert_eq!(gone.len(), 2);
            let fields = properties(&gone[0], VOICE);
            assert_eq!(fields["Calls"].0.as_iter().unwrap().count(), 0);
            assert_eq!(gone[1].path().unwrap(), modem(slot));
            assert_eq!(gone[1].member().as_deref(), Some("CallDeleted"));
            assert_eq!(gone[1].read1::<ObjectPath>().unwrap(), call_path(id));
            assert!(calls.announce(&backend, &voice, id).is_none());
            let old = (CallState::Incoming, Reason::Incoming);
            let new = (CallState::Ended, Reason::Ended);
            backend.call_observed(owner, id, new.0, new.1).unwrap();
            assert_eq!(backend.object(id).unwrap().state, State::Call(new.0, new.1));
            let fields = call_delta(old, new);
            assert_eq!(fields["State"].0.as_i64(), Some(7));
            assert_eq!(fields["StateReason"].0.as_i64(), Some(4));
            assert!(calls
                .transition(owner, id, old, new)
                .iter()
                .all(Option::is_none));
            backend.delete(owner, id).unwrap();
            let events = backend.drain().collect::<Vec<_>>();
            assert!(calls
                .before_removal(Some(owner), &backend, &events)
                .is_empty());
            assert!(calls.sync(slot, Some(owner), hidden()).is_empty());
        }
    }

    #[test]
    fn terminal_clears_hold_once_before_state_and_never_for_a_different_owner() {
        for slot in Slot::ALL {
            let (mut backend, owner, id) = incoming(slot);
            let fresh = Binding {
                generation: owner.generation + 1,
                ..owner
            };
            let mut calls = PublishedCalls::default();
            calls.sync(slot, Some(owner), std::iter::once((owner, id)));
            backend
                .call_observed(owner, id, CallState::Active, Reason::Accepted)
                .unwrap();
            backend.drain().for_each(drop);
            assert!(calls.hold(fresh, id, true).is_none());
            assert!(calls.hold(owner, id, true).is_some());
            assert!(calls.hold(owner, id, true).is_none());
            backend
                .call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            backend.delete(owner, id).unwrap();
            let events = backend.drain().collect::<Vec<_>>();
            assert!(calls
                .before_removal(Some(fresh), &backend, &events)
                .is_empty());
            let mut sent = calls.before_removal(Some(owner), &backend, &events);
            assert!(calls.hold(owner, id, false).is_none());
            sent.extend(calls.sync(slot, Some(owner), std::iter::empty()));
            assert_eq!(sent.len(), 5);
            assert_eq!(properties(&sent[0], CALL)[CAN_HOLD].0.as_u64(), Some(0));
            assert_eq!(properties(&sent[1], CALL)["State"].0.as_i64(), Some(7));
            assert_eq!(sent[2].read3::<i32, i32, u32>().unwrap(), (4, 7, 4));
            assert!(properties(&sent[3], VOICE).contains_key("Calls"));
            assert_eq!(sent[4].member().as_deref(), Some("CallDeleted"));
            assert!(calls.is_empty());
        }
    }

    #[test]
    fn committed_terminal_state_precedes_deletion_only_for_an_exported_owner() {
        for slot in Slot::ALL {
            let (mut backend, owner, id) = incoming(slot);
            let mut calls = PublishedCalls::default();
            calls.sync(slot, Some(owner), std::iter::once((owner, id)));
            backend
                .call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            backend.delete(owner, id).unwrap();
            let events = backend.drain().collect::<Vec<_>>();
            let fresh = Binding {
                slot,
                generation: 2,
            };
            for other in [None, Some(fresh)] {
                assert!(calls.before_removal(other, &backend, &events).is_empty());
            }
            let mut sent = calls.before_removal(Some(owner), &backend, &events);
            sent.extend(calls.sync(slot, Some(owner), std::iter::empty()));
            assert_eq!(sent.len(), 4);
            assert_eq!(properties(&sent[0], CALL)["State"].0.as_i64(), Some(7));
            assert_eq!(sent[1].read3::<i32, i32, u32>().unwrap(), (3, 7, 4));
            assert!(properties(&sent[2], VOICE).contains_key("Calls"));
            assert_eq!(sent[3].member().as_deref(), Some("CallDeleted"));
            assert!(calls
                .before_removal(Some(owner), &backend, &events)
                .is_empty());
        }
    }

    #[test]
    fn replacement_drops_old_membership_and_never_adopts_stale_paths() {
        for slot in Slot::ALL {
            let (mut backend, owner, id) = incoming(slot);
            let mut calls = PublishedCalls::default();
            let first = || std::iter::once((owner, id));
            assert_eq!(calls.sync(slot, Some(owner), first()).len(), 1);
            let other = Slot::ALL.into_iter().find(|&s| s != slot).unwrap();
            assert!(calls.sync(other, Some(owner), first()).is_empty());
            assert!(calls.contains(owner, id));
            let fresh = Binding {
                slot,
                generation: 2,
            };
            backend
                .update_line(Line {
                    owner: fresh,
                    state: LineState::Home,
                })
                .unwrap();
            let new = backend.incoming_cs(fresh, 1).unwrap().object();
            assert_ne!(id, new);
            assert!(calls.sync(slot, Some(fresh), first()).is_empty());
            assert!(!calls.contains(owner, id));
            let both = || [(owner, id), (fresh, new)].into_iter();
            assert_eq!(calls.sync(slot, Some(fresh), both()).len(), 1);
            assert!(!calls.contains(fresh, id));
            assert!(calls.contains(fresh, new));
            assert!(calls.sync(slot, None, both()).is_empty());
            assert!(!calls.contains(fresh, new));
            assert!(calls
                .sync(
                    slot,
                    Some(Binding {
                        slot,
                        generation: 0
                    }),
                    both()
                )
                .is_empty());
        }
    }

    #[test]
    fn only_different_public_values_are_signalled() {
        for slot in Slot::ALL {
            let (_, owner, id) = incoming(slot);
            let mut calls = PublishedCalls::default();
            calls.sync(slot, Some(owner), std::iter::once((owner, id)));
            let initial = (CallState::Incoming, Reason::Incoming);
            let waiting = (CallState::Waiting, Reason::Incoming);
            let [clear, change, transition] = calls.transition(owner, id, initial, waiting);
            assert!(clear.is_none());
            let fields = properties(&change.unwrap(), CALL);
            assert_eq!(fields.len(), 1);
            assert_eq!(fields["State"].0.as_i64(), Some(6));
            let event = transition.unwrap();
            assert_eq!(event.member().as_deref(), Some("StateChanged"));
            assert_eq!(event.read3::<i32, i32, u32>().unwrap(), (3, 6, 2));
            assert!(calls
                .transition(owner, id, waiting, waiting)
                .iter()
                .all(Option::is_none));
            let [clear, correction, state] = calls.transition(
                owner,
                id,
                (CallState::Held, Reason::Accepted),
                (CallState::Held, Reason::None),
            );
            assert!(clear.is_none());
            let fields = properties(&correction.unwrap(), CALL);
            assert_eq!(fields.len(), 1);
            assert_eq!(fields["StateReason"].0.as_i64(), Some(0));
            assert!(state.is_none());
            let [clear, change, end] =
                calls.transition(owner, id, waiting, (CallState::Ended, Reason::Ended));
            assert!(clear.is_none());
            assert_eq!(properties(&change.unwrap(), CALL).len(), 2);
            assert_eq!(end.unwrap().read3::<i32, i32, u32>().unwrap(), (6, 7, 4));
        }
    }

    #[test]
    fn early_end_cancels_call_added_without_hiding_history() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            let mut voice = a22x_voice_service::Service::new(false, false);
            voice.seed(owner, 0).unwrap();
            let id = backend.incoming_cs(owner, 1).unwrap().object();
            assert!(call_added(&backend, &voice, None, id).is_none());
            assert!(call_added(
                &backend,
                &voice,
                Some(Binding {
                    slot,
                    generation: 2
                }),
                id
            )
            .is_none());
            let live = call_added(&backend, &voice, Some(owner), id).unwrap();
            assert_eq!(live.path().unwrap(), modem(slot));
            assert_eq!(live.member().as_deref(), Some("CallAdded"));
            let path = child(id, backend.object(id).unwrap().state);
            assert_eq!(live.read1::<ObjectPath>().unwrap(), path);
            backend
                .call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            assert!(voice.visible(&backend, owner, id));
            assert!(call_added(&backend, &voice, Some(owner), id).is_none());
            backend.delete(owner, id).unwrap();
            assert!(call_added(&backend, &voice, Some(owner), id).is_none());
        }
    }
}
