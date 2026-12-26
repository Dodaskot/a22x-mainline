//! Translate a committed backend batch into standard MM signals and replies.
use super::*;
use crate::{
    api::{child, per_sim::call_signal},
    engine::{Admission, WaitingOffer},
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
#[path = "decline_tests.rs"]
mod decline_tests;
#[cfg(all(test, not(feature = "service")))]
#[path = "missed_tests.rs"]
mod missed_tests;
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
    /// StateFailedReason, with the state FAILED only.
    failed: u32,
    unlock: u32,
    quality: (u32, bool),
    packet: u32,
    mask: u32,
    /// How often a wrong PIN or PUK may still be entered.
    tries: [Option<u32>; 2],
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
            failed: 0,
            unlock: radio.unlock,
            quality: radio.quality,
            packet: radio.packet,
            mask: 0,
            tries: [None; 2],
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
            "StateFailedReason",
            previous.failed,
            self.failed,
        );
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
            &mut delta.modem,
            "UnlockRetries",
            tries(previous.tries),
            tries(self.tries),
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

/// By MMModemLock: 2 is the PIN, 4 the PUK. No key: nobody has said it.
fn tries(left: [Option<u32>; 2]) -> HashMap<u32, u32> {
    let known = [2, 4].into_iter().zip(left);
    known.filter_map(|(lock, n)| Some((lock, n?))).collect()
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

// A desktop client may have asked for the lines while the service was
// starting. A successful startup need not change any SIM epoch or flag.
// Wake that client once, without an extra timer or a second message when
// the parent is already publishing the final snapshot.
fn line_readers_ready(was_waiting: &mut bool, waiting: bool) -> bool {
    std::mem::replace(was_waiting, waiting) && !waiting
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

pub(super) fn call_path(id: Id) -> ObjectPath {
    child(id, State::Call(CallState::Draft, Reason::None))
}

const LOCAL_DECLINE: &str = "A22xLocalDecline";

const LOCAL_HANGUP: &str = "A22xLocalHangup";

// True only for an incoming call that ended before any client could show it.
const MISSED: &str = "A22xMissed";

// A rule of the user refused this caller. It never rang, and no client may
// alert for it.
const BLOCKED: &str = "A22xBlocked";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalEnd {
    Decline,
    Hangup(CallState),
}

#[derive(Clone, Copy)]
enum Attribution {
    Requested(u64, LocalEnd),
    Confirmed(LocalEnd),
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
        // A status report is made by this owner and has no spool record.
        object.direction == Direction::Outgoing
            || object.sms_report
            || (owns && self.valid(object.owner, verify))
    }
}

// DeleteCall can hide an IMS leg before the backend retires it. Compare the
// public list at each commit, including commits with no backend events.
// Signal baselines expire with the exported path and its SIM generation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct CallSignals {
    added: bool,
    can_hold: bool,
    peer_hold: bool,
    sound: (u32, bool),
    party: Party,
    over_wifi: bool,
    wifi_quality: &'static str,
    waiting: Option<(u64, WaitingOffer)>,
}

/// What a client shows of a conference. Its parts change in one signal.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Party {
    member: bool,
    joining: bool,
    can_join: bool,
}

impl Party {
    fn changes(self, prior: Self) -> Props {
        let mut fields = Props::new();
        for (name, old, new) in [
            ("Multiparty", prior.member, self.member),
            (JOINING, prior.joining, self.joining),
            (CAN_JOIN, prior.can_join, self.can_join),
        ] {
            if old != new {
                fields.insert(name.into(), value(new));
            }
        }
        fields
    }
}

#[derive(Default)]
struct CallList {
    owner: Option<Binding>,
    ids: BTreeMap<Id, CallSignals>,
    local_ends: BTreeMap<Id, Attribution>,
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
            list.local_ends.clear();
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
        list.local_ends.retain(|id, _| next.contains_key(id));
        list.ids = next;
        messages
    }

    fn contains(&self, owner: Binding, id: Id) -> bool {
        let list = &self.0[owner.slot as usize];
        list.owner == Some(owner) && list.ids.contains_key(&id)
    }

    // An attributed or requested local end also means the call was known.
    fn announced(&self, owner: Binding, id: Id) -> bool {
        let list = &self.0[owner.slot as usize];
        list.owner == Some(owner)
            && (list.ids.get(&id).is_some_and(|flags| flags.added)
                || list.local_ends.contains_key(&id))
    }

    // Withdraw a prior answer before publishing a different peer, even if
    // both the old and new arrangements permit Call.Accept on this path.
    fn revoke_waiting(
        &mut self,
        current: Option<Binding>,
        live: impl Fn(Id) -> Option<(u64, WaitingOffer)>,
    ) -> Vec<Message> {
        let Some(owner) = current else { return vec![] };
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return vec![];
        }
        list.ids
            .iter_mut()
            .filter_map(|(&id, flags)| {
                if flags.waiting.is_none() || flags.waiting == live(id) {
                    return None;
                }
                flags.waiting = None;
                Some(changed(
                    &call_path(id),
                    CALL,
                    properties! {CAN_ACCEPT_WAITING=>false},
                ))
            })
            .collect()
    }

    fn offer_waiting(
        &mut self,
        owner: Binding,
        id: Id,
        offer: (u64, WaitingOffer),
    ) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        if flags.waiting.is_some() {
            return None;
        }
        flags.waiting = Some(offer);
        Some(changed(
            &call_path(id),
            CALL,
            properties! {CAN_ACCEPT_WAITING=>true},
        ))
    }

    fn party(&mut self, owner: Binding, id: Id, now: Party) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        let fields = now.changes(std::mem::replace(&mut flags.party, now));
        (!fields.is_empty()).then(|| changed(&call_path(id), CALL, fields))
    }

    fn peer_hold(&mut self, owner: Binding, id: Id, holds: bool) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        (std::mem::replace(&mut flags.peer_hold, holds) != holds)
            .then(|| changed(&call_path(id), CALL, properties! {HELD_BY_PEER=>holds}))
    }

    fn sound(&mut self, owner: Binding, id: Id, now: (u32, bool)) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let prior = std::mem::replace(&mut list.ids.get_mut(&id)?.sound, now);
        let mut fields = Props::new();
        if prior.0 != now.0 {
            fields.insert(AUDIO_RATE.into(), value(now.0));
        }
        if prior.1 != now.1 {
            fields.insert(HD_VOICE.into(), value(now.1));
        }
        (!fields.is_empty()).then(|| changed(&call_path(id), CALL, fields))
    }

    fn over_wifi(&mut self, owner: Binding, id: Id, wifi: bool) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        (std::mem::replace(&mut flags.over_wifi, wifi) != wifi)
            .then(|| changed(&call_path(id), CALL, properties! {OVER_WIFI=>wifi}))
    }

    fn wifi_quality(&mut self, owner: Binding, id: Id, word: &'static str) -> Option<Message> {
        let list = &mut self.0[owner.slot as usize];
        if list.owner != Some(owner) {
            return None;
        }
        let flags = list.ids.get_mut(&id)?;
        (std::mem::replace(&mut flags.wifi_quality, word) != word).then(|| {
            changed(
                &call_path(id),
                CALL,
                properties! {WIFI_QUALITY=>word.to_owned()},
            )
        })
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

    fn end_target(&self, b: &Backend, cmd: &api::Command) -> Option<(Id, LocalEnd)> {
        let api::Action::Hangup(id) = cmd.action else {
            return None;
        };
        let o = b.object(id).ok()?;
        if o.owner != cmd.owner || !self.contains(cmd.owner, id) {
            return None;
        }
        let kind = match o.state {
            State::Call(CallState::Incoming | CallState::Waiting, _)
                if o.direction == Direction::Incoming =>
            {
                LocalEnd::Decline
            }
            State::Call(phase @ (CallState::Active | CallState::Held), _)
                if b.unresolved().is_none() =>
            {
                LocalEnd::Hangup(phase)
            }
            _ => return None,
        };
        Some((id, kind))
    }

    fn request_end(&mut self, b: &Backend, owner: Binding, id: Id, serial: u64, kind: LocalEnd) {
        if !self.contains(owner, id) {
            return;
        }
        if let LocalEnd::Hangup(_) = kind {
            // A direct CS release has a new ticket. A direct IMS handoff
            // can already have committed its terminal state. An accepted
            // group operation still awaiting a roster is neither.
            let ticket = b.unresolved().is_some_and(|t| {
                t.owner() == owner
                    && t.object() == id
                    && t.action() == a22x_telephony::backend::Action::Hangup
            });
            let ended = b.object(id).is_ok_and(|o| {
                o.owner == owner && o.state == State::Call(CallState::Ended, Reason::Ended)
            });
            if !ticket && !ended {
                return;
            }
        }
        self.0[owner.slot as usize]
            .local_ends
            .insert(id, Attribution::Requested(serial, kind));
    }

    // Only the addressed Hangup and the terminal event in its successful
    // completion batch can prove a local action. An early write receipt
    // cannot label a later remote release. Never infer one from reason 4.
    fn finish_local_ends(&mut self, events: &[Change], replies: &[api::Completion]) {
        use CallState::{Ended, Incoming, Waiting};
        for list in &mut self.0 {
            let Some(owner) = list.owner else { continue };
            list.local_ends.retain(|&id, state| {
                let Attribution::Requested(serial, kind) = *state else {
                    return true;
                };
                let mut ended = false;
                for change in events {
                    let Change::State {
                        id: call,
                        owner: line,
                        old,
                        new,
                    } = *change
                    else {
                        continue;
                    };
                    if line != owner || call != id {
                        continue;
                    }
                    if ended {
                        return false;
                    }
                    match (kind, old, new) {
                        (
                            LocalEnd::Decline,
                            State::Call(Incoming | Waiting, _),
                            State::Call(Incoming | Waiting, _),
                        ) => (),
                        (
                            LocalEnd::Decline,
                            State::Call(Incoming | Waiting, _),
                            State::Call(Ended, Reason::Ended),
                        ) => ended = true,
                        (
                            LocalEnd::Hangup(phase),
                            State::Call(prior, _),
                            State::Call(Ended, Reason::Ended),
                        ) if phase == prior => ended = true,
                        _ => return false,
                    }
                }
                let mut exact = replies
                    .iter()
                    .filter(|r| r.serial == serial && r.owner == owner);
                let Some(reply) = exact.next() else {
                    return !ended;
                };
                if !ended
                    || exact.next().is_some()
                    || !matches!(reply.result, Ok(api::Response::Empty))
                {
                    return false;
                }
                *state = Attribution::Confirmed(kind);
                true
            });
        }
    }

    fn local_end(&self, owner: Binding, id: Id) -> Option<LocalEnd> {
        if !self.contains(owner, id) {
            return None;
        }
        match self.0[owner.slot as usize].local_ends.get(&id)? {
            Attribution::Confirmed(kind) => Some(*kind),
            Attribution::Requested(..) => None,
        }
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
        let mut fields = call_delta(old, new);
        if fields.is_empty() || !self.contains(owner, id) {
            return [None, None, None];
        }
        if new == (CallState::Ended, Reason::Ended) {
            let flag = match self.local_end(owner, id) {
                Some(LocalEnd::Decline) => Some(LOCAL_DECLINE),
                Some(LocalEnd::Hangup(phase)) if phase == old.0 => Some(LOCAL_HANGUP),
                _ => None,
            };
            if let Some(flag) = flag {
                fields.insert(flag.into(), value(true));
            }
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
// object stays visible for StateChanged, GetAll and DeleteCall. Only a call
// which the backend holds as never presented is announced after its end.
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
    if (phase == CallState::Ended && backend.missed(id).is_none())
        || !voice.visible(backend, o.owner, id)
    {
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

    /// A call may ring and end within one turn. Its CallAdded has not been
    /// sent, so nobody could answer or refuse it. Keep it as a missed call,
    /// unless this batch holds an answer or the end has another known cause.
    fn keep_unseen_ends(&mut self, events: &[Change]) {
        for &id in &self.work.announce {
            let Ok(o) = self.backend.object(id) else {
                continue;
            };
            let answered = events.iter().any(|e| {
                matches!(e, Change::State {
                    id: call,
                    new: State::Call(CallState::Active | CallState::Held, _),
                    ..
                } if *call == id)
            });
            let refused = self
                .work
                .voice
                .view(&self.backend, o.owner, id)
                .is_ok_and(|v| v.reason == Reason::Declined);
            if !answered && !refused && !self.calls.announced(o.owner, id) {
                self.backend.end_unseen(id);
            }
        }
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

    pub(super) fn voice_props(&self, slot: Slot, key: Option<&str>) -> Option<Props> {
        self.work.voice_ready.then(|| {
            let management = self.work.voice.call_management(self.work.cs_multi);
            let mut fields = voice_fields(management, key, || self.paths(slot, Service::Voice));
            if management {
                fields.insert(CAN_ADD.into(), value(self.add_permission(slot)));
            }
            fields
        })
    }

    fn party(&self, id: Id, phase: CallState) -> Party {
        let voice = &self.work.voice;
        Party {
            member: voice.conference_member(id),
            joining: voice.joining(id),
            can_join: phase == CallState::Held && self.work.join_available(&self.backend, id),
        }
    }

    fn add_permission(&self, slot: Slot) -> bool {
        self.work
            .add_available(&self.backend, self.backend.line(slot).owner)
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

    pub(super) fn radio_fields(&self, slot: Slot, radio: Radio, state: i32) -> RadioFields {
        let mut fields = RadioFields::base(radio, state);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if slot == Slot::Two {
            fields.network = self.facility.network(radio, state);
            fields.mask = self.facility.mask(radio);
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(shown) = self.sim_lock_shown(slot, radio) {
            fields.mask = u32::from(shown.enabled == Some(true));
            fields.tries = [shown.pin, shown.puk];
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
        if self.work.modem_silent() {
            // As in `stopped`: with both, the desktop says that it has stopped.
            fields.network.state = -1; // MM_MODEM_STATE_FAILED
            fields.failed = 1; // MM_MODEM_STATE_FAILED_REASON_UNKNOWN
        }
        fields
    }

    pub(super) fn announce_radio(&mut self) -> Result<()> {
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(fields) = out.get_mut(MODEM) {
            // Of this very card only; another one starts without a number.
            let owner = self.backend.line(slot).owner;
            fields.insert("OwnNumbers".into(), value(self.books.own_numbers(owner)));
        }
        #[cfg(not(feature = "guest"))]
        if let (Some(modes), Some(fields)) = (self.shown_modes(), out.get_mut(MODEM)) {
            fields.insert("CurrentModes".into(), value(modes[slot as usize]));
            // Both SIMs take each of the four choices, 5G only while they
            // carry the data.
            if radio.status.unlocked() && self.backend.line(slot).owner.generation != 0 {
                fields.insert(
                    "SupportedModes".into(),
                    value(crate::modes::SUPPORTED.to_vec()),
                );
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

    fn waiting_permission(&self, object: &Object) -> Option<(u64, WaitingOffer)> {
        let owner = object.owner;
        if !matches!(object.state, State::Call(CallState::Waiting, _))
            || self.authority_binding(owner.slot) != Some(owner)
        {
            return None;
        }
        let epoch = self.authority_child_epoch(object)?;
        let offer = self.work.waiting_offer(&self.backend, owner, object.id)?;
        if let Some((peer, _)) = offer.peer {
            let other = self.backend.object(peer).ok()?;
            if other.owner != owner || self.authority_child_epoch(other) != Some(epoch) {
                return None;
            }
        }
        Some((epoch, offer))
    }

    /// The codec and the HD mark of one call.
    fn call_sound(&self, id: Id) -> (u32, bool) {
        let voice = &self.work.voice;
        let sending = self.work.audio.as_ref().is_some_and(|a| a.talking(id));
        (
            voice.audio_rate(&self.backend, id).map_or(0, u32::from),
            voice.hd(&self.backend, id, sending),
        )
    }

    /// All calls of a line use the one registration which it has.
    pub(super) fn over_wifi(&self, object: &Object) -> bool {
        #[cfg(all(feature = "swu", not(feature = "guest")))]
        if !matches!(object.state, State::Call(CallState::Ended, _)) {
            return self.wifi_over(object.owner.slot).call;
        }
        let _ = object;
        false
    }

    fn wifi_quality(&self, _object: &Object) -> &'static str {
        #[cfg(all(feature = "swu", not(feature = "guest")))]
        if self.over_wifi(_object) {
            let meter = &self.wifi_meters[_object.owner.slot as usize];
            return meter.word().map_or("", |q| q.word());
        }
        ""
    }

    pub(super) fn object_view(&self, object: &Object) -> Interfaces {
        let (interface, mut fields) = mm_child(object);
        if let State::Call(phase, _) = object.state {
            terminal_reason(&self.backend, &self.work.voice, object, &mut fields);
            fields.insert(
                CAN_ACCEPT_WAITING.into(),
                value(self.waiting_permission(object).is_some()),
            );
            fields.insert(
                YIELDED.into(),
                value(phase == CallState::Ended && self.work.yielded.contains(&object.id)),
            );
            fields.insert(
                CONFERENCE.into(),
                value(self.work.conferences.contains(&object.id)),
            );
            let party = self.party(object.id, phase);
            for (name, set) in [
                ("Multiparty", party.member),
                (JOINING, party.joining),
                (CAN_JOIN, party.can_join),
            ] {
                fields.insert(name.into(), value(set));
            }
            fields.insert(
                HELD_BY_PEER.into(),
                value(self.work.voice.held_by_peer(&self.backend, object.id)),
            );
            let (rate, hd) = self.call_sound(object.id);
            fields.insert(AUDIO_RATE.into(), value(rate));
            fields.insert(HD_VOICE.into(), value(hd));
            fields.insert(OVER_WIFI.into(), value(self.over_wifi(object)));
            fields.insert(
                WIFI_QUALITY.into(),
                value(self.wifi_quality(object).to_owned()),
            );
            fields.insert(
                CAN_HOLD.into(),
                value(hold_value(phase, || {
                    self.work.hold_available(&self.backend, object.id)
                })),
            );
            let local = if phase == CallState::Ended
                && fields
                    .get("StateReason")
                    .is_some_and(|v| v.0.as_i64() == Some(Reason::Ended as i64))
            {
                self.calls.local_end(object.owner, object.id)
            } else {
                None
            };
            #[cfg(all(feature = "service", not(feature = "guest")))]
            fields.insert(
                FORWARDED.into(),
                value(self.line_services.forwarded(object.id)),
            );
            fields.insert(
                LOCAL_DECLINE.into(),
                value(local == Some(LocalEnd::Decline)),
            );
            fields.insert(
                LOCAL_HANGUP.into(),
                value(matches!(local, Some(LocalEnd::Hangup(_)))),
            );
            fields.insert(
                MISSED.into(),
                value(self.backend.missed(object.id) == Some(true)),
            );
            fields.insert(
                BLOCKED.into(),
                value(self.backend.missed(object.id) == Some(false)),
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
                    data: rx
                        .inbox
                        .data(object.id)
                        .or_else(|| rx.inbox.binary(object.id)),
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
            .call_binding(slot)
            .filter(|_| self.work.voice_ready && self.work.enabled());
        let mut calls = std::mem::take(&mut self.calls);
        let revoked = calls.revoke_waiting(current, |id| {
            self.waiting_permission(self.backend.object(id).ok()?)
        });
        let retiring = calls.before_removal(current, &self.backend, events);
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
        for message in revoked.into_iter().chain(retiring).chain(messages) {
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
        self.pause_call_rules();
        self.work.audio_sync(&self.backend).map_err(|_| "audio")?;
        if let Some(controller) = &self.work.audio {
            let p = controller.properties();
            if p != self.mixer {
                self.send(changed(ROOT, AUDIO, audio_delta(self.mixer, p)))?;
                self.mixer = p;
            }
            let rows = headset_rows(controller);
            if rows != self.headsets {
                let fields = properties! {HEADSETS=>rows.clone()};
                self.send(changed(ROOT, AUDIO, fields))?;
                self.headsets = rows;
            }
        }
        self.work.settle_lines(&mut self.backend);
        #[cfg(not(feature = "service"))]
        self.work.fixture_flush().map_err(|_| "fixture")?;
        self.work.record_missed(&mut self.backend);
        let events: Vec<_> = self.backend.drain().collect();
        self.calls.finish_local_ends(&events, &self.work.completed);
        self.keep_unseen_ends(&events);
        self.watch_emergency(&events);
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
                    self.outgoing_step(owner, id, new, reason);
                    // The cause goes first, so that a client which acts on
                    // the end already knows it.
                    if new == CallState::Ended && self.work.yielded.contains(&id) {
                        self.send(changed(&call_path(id), CALL, properties! {YIELDED=>true}))?;
                    }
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
                if let Some(offer) = self.waiting_permission(object) {
                    if let Some(message) = self.calls.offer_waiting(object.owner, object.id, offer)
                    {
                        self.send(message)?;
                    }
                }
                let allowed =
                    hold_value(phase, || self.work.hold_available(&self.backend, object.id));
                if let Some(message) = self.calls.hold(object.owner, object.id, allowed) {
                    self.send(message)?;
                }
            }
        }
        if self.work.voice.call_management(self.work.cs_multi) {
            for slot in Slot::ALL {
                let allowed = self.add_permission(slot);
                let i = slot as usize;
                if std::mem::replace(&mut self.can_add[i], allowed) != allowed
                    && self.published_radio(slot).is_some()
                {
                    self.send(changed(&modem(slot), VOICE, properties! {CAN_ADD=>allowed}))?;
                }
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let mut held = Vec::new();
        for object in self.backend.objects() {
            if !matches!(object.state, State::Call(..)) {
                continue;
            }
            let holds = self.work.voice.held_by_peer(&self.backend, object.id);
            if let Some(message) = self.calls.peer_hold(object.owner, object.id, holds) {
                self.send(message)?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                held.push((object.owner, holds));
            }
            let wifi = self.over_wifi(object);
            if let Some(message) = self.calls.over_wifi(object.owner, object.id, wifi) {
                self.send(message)?;
            }
            let word = self.wifi_quality(object);
            if let Some(message) = self.calls.wifi_quality(object.owner, object.id, word) {
                self.send(message)?;
            }
            let sound = self.call_sound(object.id);
            if let Some(message) = self.calls.sound(object.owner, object.id, sound) {
                self.send(message)?;
            }
            let State::Call(phase, _) = object.state else {
                continue;
            };
            let party = self.party(object.id, phase);
            if let Some(message) = self.calls.party(object.owner, object.id, party) {
                self.send(message)?;
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        for (owner, holds) in held {
            self.line_event(
                owner,
                if holds {
                    "held-by-peer"
                } else {
                    "resumed-by-peer"
                },
            );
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
        let readers_ready = line_readers_ready(
            &mut self.line_readers_waiting,
            self.policy
                .is_some_and(crate::admission::Admission::waiting_for_pair),
        );
        if let Some(message) = authority_signal(
            parent_will_notify,
            grant_changed || readers_ready,
            authority,
            self.authority.generations(),
        ) {
            self.send(message)?;
        }
        // A discard-only MWI can be the sole change, with no SMS object.
        // A replaced parent announces the final view from update() instead.
        #[cfg(not(feature = "guest"))]
        self.publish_mailboxes()?;
        if !parent_will_notify {
            self.publish_voicemail()?;
            self.publish_registration()?;
        }
        for completion in std::mem::take(&mut self.work.completed) {
            self.outgoing_answer(&completion);
            // A setup failure before admission already returned its error.
            let Some(pending) = self.pending.remove(&completion.serial) else {
                continue;
            };
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if completion.result.is_err() {
                if let Some((owner, event)) = pending.hold_refused() {
                    self.line_event(owner, event);
                }
            }
            let response = self.finish_reply(pending, completion)?;
            self.send(response)?;
        }
        Ok(())
    }

    /// Whether this client may send this very command now. Nothing is done.
    pub(super) fn may_start(&self, m: &Message) -> bool {
        let command = m.path().zip(m.interface()).zip(m.member());
        let command = command.and_then(|((path, interface), member)| {
            crate::api::decode_with_generation(
                &self.backend,
                &path,
                &interface,
                &member,
                m,
                #[cfg(not(feature = "service"))]
                self.work.voice_fixture.is_some(),
                |owner, epoch| self.authority_matches(owner, epoch),
            )
            .ok()
        });
        command.is_some_and(|command| {
            self.admit_dispatch(m)
                .is_ok_and(|approval| approval.verify(self, &command).is_ok())
        })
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
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if matches!(
                op,
                a22x_data_service::bearer::Request::SimpleConnect(_)
                    | a22x_data_service::bearer::Request::BearerConnect
            ) {
                let data = self.data.as_ref();
                let call = self
                    .backend
                    .objects()
                    .find(|o| {
                        matches!(o.state, a22x_telephony::backend::State::Call(s, _)
                            if !matches!(s, a22x_telephony::backend::CallState::Draft
                                | a22x_telephony::backend::CallState::Ended))
                    })
                    .map(|o| o.owner.slot);
                if let Some(reason) = super::connect_wait::connect_refusal(
                    slot,
                    data.and_then(crate::data::Controller::data_sim),
                    // A choice not yet read may be this SIM: no refusal.
                    data.and_then(crate::data::Controller::moving_to)
                        .or_else(|| {
                            data.is_some_and(crate::data::Controller::choice_unsettled)
                                .then_some(slot)
                        }),
                    call,
                ) {
                    #[cfg(not(test))]
                    eprintln!(
                        "a22x-modemd: data {member} SIM{} refused: {reason}",
                        slot.number()
                    );
                    if let Some(data) = self.data.as_mut() {
                        data.connect_refused(slot);
                    }
                    return Err(crate::bus::not_for_data(&reason));
                }
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            let connect = matches!(
                op,
                a22x_data_service::bearer::Request::SimpleConnect(_)
                    | a22x_data_service::bearer::Request::BearerConnect
            );
            let owner = self.backend.line(slot).owner;
            let sender = m.sender().ok_or_else(invalid)?;
            let data = self.data.as_mut().ok_or_else(|| failure("Unsupported"))?;
            // Name the stage of every refused data request once per call.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            let (carrier, chosen) = (data.carrier(), data.data_sim());
            let refused = |stage: &str, e: a22x_telephony::Error| {
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: data {member} SIM{} refused at {stage} ({e:?})",
                    slot.number()
                );
                #[cfg(test)]
                let _ = stage;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if let Some(reason) = connect
                    .then(|| super::connect_wait::prepare_refusal(slot, e, carrier, chosen))
                    .flatten()
                {
                    return (crate::bus::not_for_data(&reason), true);
                }
                (failure(e.mm()), false)
            };
            let admitted = match data.refresh(&mut self.work, self.radios) {
                Ok(()) => data
                    .prepare(&mut self.work, owner, op, &sender)
                    .map_err(|e| refused("prepare", e)),
                Err(e) => Err(refused("refresh", e)),
            };
            return match admitted {
                Ok(serial) => Ok((owner, Admission::Await(serial))),
                Err((error, latched)) => {
                    if latched {
                        data.connect_refused(slot);
                    }
                    #[cfg(all(feature = "service", not(feature = "guest")))]
                    if connect && !latched {
                        data.connect_failed(slot);
                    }
                    Err(error)
                }
            };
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
        let target = self.calls.end_target(&self.backend, &command);
        let cs = self.radios[owner.slot as usize].is_some_and(|r| r.circuit);
        let result = self
            .work
            .perform(&mut self.backend, command, wrapped, cs)
            .map_err(|e| failure(e.mm()))?;
        if let (Some((id, kind)), Admission::Await(serial)) = (target, &result) {
            self.calls
                .request_end(&self.backend, owner, id, *serial, kind);
        }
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
    fn early_line_readers_are_woken_once_per_startup() {
        for initial in [false, true] {
            for owners in [[0, 0], [1, 0], [0, 2], [1, 2]] {
                for parent in [false, true] {
                    let mut waiting = initial;
                    for (now, edge) in [
                        (initial, false),
                        (false, initial),
                        (false, false),
                        (true, false),
                        (true, false),
                        (false, true),
                        (false, false),
                    ] {
                        let ready = line_readers_ready(&mut waiting, now);
                        assert_eq!(ready, edge);
                        let message = authority_signal(parent, ready, false, owners);
                        assert_eq!(message.is_some(), edge && !parent);
                        if let Some(message) = message {
                            assert_eq!(message.member().as_deref(), Some("Changed"));
                            assert_eq!(message.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
                        }
                    }
                }
            }
        }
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
