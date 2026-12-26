//! Production boundary. The canonical MM API supplies read-only state.
//! Every mutation is one typed Invoke on the currently pinned authority.
use super::*;
use dbus::arg::ArgType;
use provider::Grant;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use authority::*;
const MAX_CLIENTS: usize = 128;
type Action<T> = std::result::Result<T, MethodErr>;

pub(super) struct Policy {
    service: u32,
    client: u32,
    clients: RefCell<BTreeSet<String>>,
    // Invalidation only. No message content, authorization or child adoption.
    display_children: RefCell<Children>,
    prepared: Option<service::Admission>,
    trial: Option<(service::Selection, Duration)>,
}

impl Policy {
    pub const TEST: bool = false;
    pub fn new(service: u32, client: u32) -> Self {
        Self {
            service,
            client,
            clients: RefCell::new(BTreeSet::new()),
            display_children: RefCell::default(),
            prepared: None,
            trial: None,
        }
    }

    #[allow(dead_code)]
    pub fn trial(
        service: u32,
        client: u32,
        selection: service::Selection,
        limit: Duration,
    ) -> Self {
        Self {
            trial: Some((selection, limit)),
            ..Self::new(service, client)
        }
    }
    pub fn publication_limit(&self) -> Option<Duration> {
        self.trial.as_ref().map(|(_, duration)| *duration)
    }
    pub fn supervised(service: u32, client: u32, prepared: service::Admission) -> Self {
        Self {
            prepared: Some(prepared),
            ..Self::new(service, client)
        }
    }
    pub fn admit(&self, bus: &Connection, radios: &Radios) -> Result<()> {
        if let Some(selected) = &self.prepared {
            selected.admit(bus, self.service, radios)?;
        }
        if let Some((selected, _)) = &self.trial {
            selected.admit(bus, self.service, radios)?;
        }
        Ok(())
    }
    pub fn revalidate(&self) -> Result<()> {
        if let Some(selected) = &self.prepared {
            selected.current()?;
        }
        Ok(())
    }

    pub fn prepare(&self, bus: &Connection, peer: &Peer<'_>) -> Result<()> {
        if uid(bus, &bus.unique_name())? != self.service || uid(bus, peer.owner)? != self.service {
            return Err(Fail::Owner);
        }
        Ok(())
    }

    fn watch(client: &str) -> String {
        format!("type='signal',sender='{DBUS}',interface='{DBUS}',path='{DBUS_PATH}',member='NameOwnerChanged',arg0='{client}'")
    }

    pub fn authorize(&self, bus: &Connection, request: &Message) -> Action<()> {
        let denied = || {
            MethodErr::from((
                "org.freedesktop.DBus.Error.AccessDenied",
                "caller unavailable",
            ))
        };
        if READ_ONLY
            && !matches!(
                (request.interface().as_deref(), request.member().as_deref()),
                (Some(INTROSPECT), Some("Introspect"))
                    | (Some(PEER), Some("Ping"))
                    | (Some(MANAGER), Some("GetModems"))
                    | (
                        Some(OF_MODEM | OF_NETWORK | OF_SIM | OF_MSG | OF_VOICE | OF_USSD),
                        Some("GetProperties")
                    )
                    | (Some(OF_NETWORK), Some("GetOperators"))
            )
        {
            return Err(denied());
        }
        let sender = request.sender().ok_or_else(denied)?;
        if !sender.starts_with(':') {
            return Err(denied());
        }
        if self.clients.borrow().contains(&*sender) {
            return Ok(());
        }
        if self.clients.borrow().len() >= MAX_CLIENTS {
            return Err(denied());
        }
        // Subscribe only to the unique connection we authorize. If the
        // caller disconnects during verification the entry is retired too.
        let rule = Self::watch(&sender);
        bus.add_match_no_cb(&rule).map_err(|_| denied())?;
        if uid(bus, &sender) != Ok(self.client) {
            let _ = bus.remove_match_no_cb(&rule);
            return Err(denied());
        }
        self.clients.borrow_mut().insert(sender.to_string());
        Ok(())
    }

    pub fn update(&self, bus: &Connection, message: &Message) -> Result<()> {
        if message.sender().as_deref() != Some(DBUS)
            || message.interface().as_deref() != Some(DBUS)
            || message.path().as_deref() != Some(DBUS_PATH)
            || message.member().as_deref() != Some("NameOwnerChanged")
        {
            return Ok(());
        }
        if let Ok((name, old, new)) = message.read3::<String, String, String>() {
            if name.starts_with(':')
                && name == old
                && new.is_empty()
                && self.clients.borrow_mut().remove(&name)
            {
                bus.remove_match_no_cb(&Self::watch(&name))
                    .map_err(|_| Fail::Bus)?;
            }
        }
        Ok(())
    }

    pub fn publish(&self, bus: &Connection, message: Message) -> Result<()> {
        if message.msg_type() != MessageType::Signal {
            bus.send(message).map_err(|_| Fail::Send)?;
            return Ok(());
        }
        if READ_ONLY
            && !matches!(
                message.interface().as_deref(),
                Some(MANAGER | OF_MODEM | OF_NETWORK | OF_SIM)
            )
        {
            return Ok(());
        }
        // Never broadcast caller IDs, received text or USSD to unrelated
        // peers. A standard discovery call registers the caller's unique
        // connection. A new process must discover the adapter again.
        for client in self.clients.borrow().iter() {
            let mut directed = message.duplicate().map_err(|_| Fail::Send)?;
            directed.set_destination(Some(client.as_str().into()));
            bus.send(directed).map_err(|_| Fail::Send)?;
        }
        Ok(())
    }
}

// A matched target alone is insufficient for the paired R1 profile. MM can
// already have seen two GetSnapshot calls on our connection while the other
// line has not yet been withdrawn or published locally. Require the exact
// *current* pair, not the original generation numbers sealed at admission.
fn published_pair(radios: &Radios, lines: &Lines) -> bool {
    lines.len() == 2
        && Slot::ALL.into_iter().all(|slot| {
            let Some(radio) = radios.get(&slot) else {
                return false;
            };
            lines
                .get(&radio.view.modem)
                .is_some_and(|(sim, physical, generation, _)| {
                    *physical == u32::from(slot.number())
                        && radio.key.slot == slot
                        && *generation != 0
                        && *generation == radio.key.generation
                        && *sim == radio.view.sim
                })
        })
}

// DeliveryState belongs to a later recipient report. A current, settled
// child and an unambiguous submission on its own line are both required.
fn settled_sms(flags: u32, pending: bool) -> bool {
    flags & SMS_AVAILABLE != 0 && flags & SMS_UNCERTAIN == 0 && !pending
}

// A display-only update cannot grant a capability or retire a child.
// Any generation, busy flag, new child or changed right needs a full view.
fn same_idle_pair(
    radios: &Radios,
    lines: &Lines,
    children: &Children,
    previous: &Children,
) -> bool {
    // Received messages can remain in MM indefinitely. Compare their
    // complete path -> (slot, generation, pending) map, not just its size.
    children == previous
        && children.iter().all(|(path, (_, _, pending))| {
            !*pending && path.starts_with("/org/freedesktop/ModemManager1/SMS/")
        })
        && published_pair(radios, lines)
        && radios.values().all(|r| {
            let fields = &r.view.properties;
            let visible = [
                (VOICE_AVAILABLE, fields.contains_key(OF_VOICE)),
                (SMS_AVAILABLE, fields.contains_key(OF_MSG)),
                (USSD_AVAILABLE, fields.contains_key(OF_USSD)),
                (RELEASE_AFTER_ANSWER, r.release_after_answer),
            ]
            .into_iter()
            .fold(
                0,
                |mask, (bit, shown)| if shown { mask | bit } else { mask },
            );
            lines.get(&r.view.modem).is_some_and(|l| l.3 == visible)
                && fields.get(OF_USSD).is_none_or(
                    |u| matches!(u.get("State"), Some(model::Field::Text(s)) if s == "idle"),
                )
        })
}

impl Bridge<'_> {
    pub(super) fn idle_pair(&self) -> Result<bool> {
        self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
        let (lines, children) = snapshot(self.bus, &self.peer)?;
        Ok(same_idle_pair(
            &self.radios,
            &lines,
            &children,
            &self.bus.policy.display_children.borrow(),
        ))
    }

    pub(super) fn grants(&self) -> Result<HashMap<ObjectPath, Grant>> {
        let (lines, children) = snapshot(self.bus, &self.peer)?;
        let mut grants = HashMap::new();
        for (modem, (sim, slot, generation, flags)) in lines {
            let key = binding(slot, generation)?;
            let emergency = if flags & VOICE_AVAILABLE != 0 {
                emergency(self.bus, &self.peer, &sim)?
            } else {
                Vec::new()
            };
            let ussd = if flags & USSD_AVAILABLE != 0 {
                let code = ussd_state(self.bus, &self.peer, &modem)?;
                let current = ussd::state(u64::from(code))?;
                match current {
                    Some("idle") if flags & USSD_BOUND == 0 => current,
                    Some("active" | "user-response") if flags & USSD_BOUND != 0 => current,
                    _ => None,
                }
            } else {
                None
            };
            grants.insert(
                modem,
                Grant {
                    key,
                    sim: sim.to_string(),
                    messaging: flags & SMS_AVAILABLE != 0,
                    voice: flags & VOICE_AVAILABLE != 0,
                    release_after_answer: flags & RELEASE_AFTER_ANSWER != 0,
                    ussd,
                    emergency,
                    sms_in_flight: flags & SMS_BUSY != 0,
                    sms_uncertain: flags & SMS_UNCERTAIN != 0,
                },
            );
        }
        // Called only by the two reads bracketing the full view. If the
        // read never settles, view_unsettled forces the next full refresh.
        self.bus.policy.display_children.replace(children);
        Ok(grants)
    }

    /// One pinned read, before or after fetching the call properties.
    /// No row means the child was withdrawn. A row rebound to a different
    /// owner is an inconsistency and cannot authorize publication.
    pub(super) fn call_binding(
        &self,
        source: &ObjectPath,
        expected: Option<&Radio>,
    ) -> Result<Option<(Binding, bool)>> {
        let (lines, children) = snapshot(self.bus, &self.peer)?;
        let Some(&(slot, generation, pending)) = children.get(source) else {
            return Ok(None);
        };
        let key = binding(slot, generation)?;
        if let Some(radio) = expected {
            let (sim, s, g, flags) = lines.get(&radio.view.modem).ok_or(Fail::Stale)?;
            if key != radio.key
                || *sim != radio.view.sim
                || (*s, *g) != (slot, generation)
                || flags & VOICE_AVAILABLE == 0
            {
                return Err(Fail::Stale);
            }
        }
        Ok(Some((key, pending)))
    }

    pub(super) fn check_authority(
        &self,
        radio: &Radio,
        op: &str,
        child: Option<&ObjectPath>,
    ) -> Action<()> {
        let (lines, children) = snapshot(self.bus, &self.peer).map_err(|_| unavailable())?;
        let (sim, slot, gen, flags) = lines.get(&radio.view.modem).ok_or_else(unavailable)?;
        let required = match op {
            "voice" | "control" | "release" => VOICE_AVAILABLE,
            "sms" | "submit" | "sms-confirm" => SMS_AVAILABLE,
            "ussd" | "ussd-start" | "ussd-respond" | "ussd-cancel" => USSD_AVAILABLE,
            _ => return Err(unavailable()),
        };
        if *sim != radio.view.sim
            || binding(*slot, *gen).ok() != Some(radio.key)
            || flags & required == 0
        {
            return Err(unavailable());
        }
        if let Some(target) = child {
            let (s, g, pending) = children.get(target).ok_or_else(unavailable)?;
            if s != slot || g != gen {
                return Err(unavailable());
            }
            if op == "release" && flags & RELEASE_AFTER_ANSWER == 0 {
                return Err(of_error(Error::Unsupported));
            }
            if *pending && matches!(op, "control" | "submit") {
                return Err(of_error(Error::InProgress));
            }
            if op == "sms-confirm" && !settled_sms(*flags, *pending) {
                return Err(unavailable());
            }
        } else if op == "sms-confirm" {
            return Err(unavailable());
        }
        if op == "submit" {
            if flags & SMS_UNCERTAIN != 0 {
                return Err(unavailable());
            }
            if lines.values().any(|(_, _, _, f)| f & SMS_BUSY != 0) {
                return Err(of_error(Error::InProgress));
            }
        }
        if matches!(op, "ussd-respond" | "ussd-cancel") && flags & USSD_BOUND == 0 {
            return Err(unavailable());
        }
        if op == "ussd-start" && lines.values().any(|(_, _, _, f)| f & USSD_BOUND != 0) {
            return Err(of_error(Error::InProgress));
        }
        Ok(())
    }

    fn envelope(
        &self,
        key: Binding,
        target: &ObjectPath,
        member: &str,
        args: Vec<Value>,
    ) -> Action<Message> {
        if READ_ONLY {
            return Err(unavailable());
        }
        let radio = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key)
            .ok_or_else(unavailable)?;
        if let Some(selected) = &self.bus.policy.prepared {
            ownership::activation(self.bus).map_err(|_| unavailable())?;
            selected
                .before_action(self.bus)
                .map_err(|_| unavailable())?;
        }
        self.peer.verify(self.bus).map_err(|_| unavailable())?;
        if let Some(selected) = self.bus.policy.prepared.as_ref().filter(|s| s.paired()) {
            let (lines, _) = snapshot(self.bus, &self.peer).map_err(|_| unavailable())?;
            if !published_pair(&self.radios, &lines) {
                return Err(unavailable());
            }
            selected.current().map_err(|_| unavailable())?;
        }
        let mut request = Message::new_method_call(self.peer.owner, ROOT, EXT, "Invoke")
            .map_err(|_| unavailable())?
            .append3(radio.view.modem.clone(), key.generation, target.clone())
            .append2(member, args);
        request.set_auto_start(false);
        Ok(request)
    }

    pub(super) fn defer_call_creation(
        &self,
        key: Binding,
        modem: &ObjectPath,
        fields: Props,
    ) -> Action<u32> {
        let request = self.envelope(key, modem, "CreateCall", vec![value(fields)])?;
        self.bus.send(request).map_err(|_| unavailable())
    }

    pub(super) fn defer_create(
        &self,
        key: Binding,
        modem: &ObjectPath,
        fields: Props,
    ) -> Action<u32> {
        let request = self.envelope(key, modem, "Create", vec![value(fields)])?;
        self.bus.send(request).map_err(|_| unavailable())
    }

    pub(super) fn submit_draft(
        &self,
        key: Binding,
        draft: &ObjectPath,
        deadline: Instant,
    ) -> Action<u32> {
        let request = self.envelope(key, draft, "Send", Vec::new())?;
        // The last R1 checks can themselves span the Create deadline.
        if Instant::now() >= deadline {
            return Err(of_error(Error::Timeout));
        }
        self.bus.send(request).map_err(|_| unavailable())
    }

    pub(super) fn dial_client(&self, ticket: &deferred::Ticket) -> bool {
        // The original client may have left while CreateCall was pending.
        // Only revalidate an admitted unique name. Never enroll a caller here.
        ticket.caller().is_some_and(|sender| {
            self.bus.policy.clients.borrow().contains(&sender)
                && uid(self.bus, &sender) == Ok(self.bus.policy.client)
        })
    }

    pub(super) fn defer_control(
        &self,
        key: Binding,
        target: &ObjectPath,
        member: &str,
        create_deadline: Option<Instant>,
    ) -> Action<u32> {
        if !matches!(
            (member, create_deadline),
            ("Start", Some(_)) | ("Accept" | "Hangup", None)
        ) {
            return Err(unavailable());
        }
        let request = self.envelope(key, target, member, vec![])?;
        // R1 admission can cross the end of the outstanding CreateCall.
        // Do not dial once its caller has already timed out.
        if create_deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Err(of_error(Error::Timeout));
        }
        self.bus.send(request).map_err(|_| unavailable())
    }

    pub(super) fn defer_mm(
        &self,
        key: Binding,
        path: &ObjectPath,
        member: &str,
        text: Option<&str>,
    ) -> Action<u32> {
        let request = self.envelope(
            key,
            path,
            member,
            text.map(|s| value(s.to_string())).into_iter().collect(),
        )?;
        self.bus.send(request).map_err(|_| unavailable())
    }
}

fn results(message: &Message) -> Option<Vec<Value>> {
    let mut input = message.iter_init();
    if message.msg_type() != MessageType::MethodReturn
        || input.arg_type() != ArgType::Array
        || &*input.signature() != "av"
        || input.next()
    {
        return None;
    }
    message.read1().ok()
}

pub(super) fn empty_reply(message: &Message) -> bool {
    results(message).is_some_and(|v| v.is_empty())
}
pub(super) fn draft_reply(message: &Message) -> Option<ObjectPath> {
    let rows = results(message)?;
    let [path] = rows.as_slice() else { return None };
    path.0.as_any().downcast_ref::<ObjectPath>().cloned()
}
pub(super) fn string_reply(message: &Message) -> Option<String> {
    let values = results(message)?;
    let [item] = values.as_slice() else {
        return None;
    };
    item.0.as_any().downcast_ref::<String>().cloned()
}

// The deployed Authority1 has nine operations. Its direct MM voice API
// grants no wrapped methods. Only an unprepared private peer can offer
// VoiceOperations v1. Do not send even the probe to the supervised MM.
fn voice_profile(
    read_only: bool,
    supervised: bool,
    trial: bool,
    query: impl FnOnce() -> Option<(u32, u32)>,
) -> u32 {
    if read_only || supervised || trial {
        return 0;
    }
    match query() {
        Some((1, flags)) if flags & !7 == 0 => flags,
        _ => 0,
    }
}

impl Bridge<'_> {
    pub(super) fn voice_support(&self) -> u32 {
        voice_profile(
            READ_ONLY,
            self.bus.policy.prepared.is_some(),
            self.bus.policy.trial.is_some(),
            || self.read_voice_profile(),
        )
    }

    fn read_voice_profile(&self) -> Option<(u32, u32)> {
        use dbus::blocking::BlockingSender;
        self.peer.verify(self.bus).ok()?;
        let mut request =
            Message::new_method_call(self.peer.owner, ROOT, EXT, "VoiceOperations").ok()?;
        request.set_auto_start(false);
        let response = self.bus.send_with_reply_and_block(request, WAIT).ok()?;
        current(self.bus, &self.peer, &response).ok()?;
        let mut input = response.iter_init();
        if response.msg_type() != MessageType::MethodReturn
            || input.arg_type() != ArgType::Struct
            || &*input.signature() != "(uu)"
            || input.next()
        {
            return None;
        }
        response.read1::<(u32, u32)>().ok()
    }

    pub(super) fn check_voice_targets(
        &self,
        key: Binding,
        active: &ObjectPath,
        waiting: Option<&ObjectPath>,
        inventory: &BTreeMap<ObjectPath, Binding>,
    ) -> Action<()> {
        let radio = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key)
            .ok_or_else(unavailable)?;
        let (lines, children) = snapshot(self.bus, &self.peer).map_err(|_| unavailable())?;
        let (sim, slot, generation, flags) =
            lines.get(&radio.view.modem).ok_or_else(unavailable)?;
        if *sim != radio.view.sim
            || binding(*slot, *generation).ok() != Some(key)
            || flags & VOICE_AVAILABLE == 0
        {
            return Err(unavailable());
        }
        // A new child that appeared during ListCalls/GetAll also blocks
        // dispatch. No implicit retargeting on either slot.
        for (path, &(s, g, pending)) in &children {
            if path.starts_with("/org/freedesktop/ModemManager1/Call/") {
                let owner = binding(s, g).map_err(|_| unavailable())?;
                if inventory.get(path) != Some(&owner) {
                    return Err(unavailable());
                }
                if pending {
                    return Err(of_error(Error::InProgress));
                }
            }
        }
        for path in std::iter::once(active).chain(waiting) {
            if children.get(path) != Some(&(*slot, *generation, false)) {
                return Err(unavailable());
            }
        }
        Ok(())
    }

    pub(super) fn submit_voice(
        &self,
        key: Binding,
        active: &ObjectPath,
        member: &str,
        argument: Value,
    ) -> Action<u32> {
        if READ_ONLY
            || self.bus.policy.prepared.is_some()
            || self.bus.policy.trial.is_some()
            || !matches!(member, "SendDtmf" | "HoldAndAccept" | "HangupAndAccept")
        {
            return Err(of_error(Error::Unsupported));
        }
        let request = self.envelope(key, active, member, vec![argument])?;
        self.bus.send(request).map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_sent_needs_a_settled_child_even_after_a_successful_reply() {
        assert!(settled_sms(SMS_AVAILABLE, false));
        assert!(!settled_sms(SMS_AVAILABLE, true));
        assert!(!settled_sms(SMS_AVAILABLE | SMS_UNCERTAIN, false));
        assert!(!settled_sms(VOICE_AVAILABLE, false));
    }

    #[test]
    fn only_a_matching_pair_and_unchanged_settled_messages_can_keep_the_display() {
        let mut current = provider::tests::roster([Some(1), Some(2)]);
        let mut lines = Lines::new();
        for r in current.values_mut() {
            let fields = &mut r.view.properties;
            fields.insert(OF_VOICE, Default::default());
            fields.insert(OF_MSG, Default::default());
            fields.insert(
                OF_USSD,
                model::Fields::from([("State", model::Field::Text("idle".into()))]),
            );
            lines.insert(
                r.view.modem.clone(),
                (
                    r.view.sim.clone(),
                    u32::from(r.key.slot.number()),
                    r.key.generation,
                    VOICE_AVAILABLE | SMS_AVAILABLE | USSD_AVAILABLE | RELEASE_AFTER_ANSWER,
                ),
            );
        }
        let empty = Children::new();
        assert!(same_idle_pair(&current, &lines, &empty, &empty));
        for r in current.values() {
            for bit in [
                VOICE_AVAILABLE,
                SMS_AVAILABLE,
                USSD_AVAILABLE,
                RELEASE_AFTER_ANSWER,
                USSD_BOUND,
                SMS_BUSY,
                SMS_UNCERTAIN,
            ] {
                let mut changed = lines.clone();
                changed.get_mut(&r.view.modem).unwrap().3 ^= bit;
                assert!(!same_idle_pair(&current, &changed, &empty, &empty));
            }
            let mut swapped = lines.clone();
            swapped.get_mut(&r.view.modem).unwrap().2 += 1;
            assert!(!same_idle_pair(&current, &swapped, &empty, &empty));
            let mut missing = lines.clone();
            missing.remove(&r.view.modem);
            assert!(!same_idle_pair(&current, &missing, &empty, &empty));
            for kind in ["Call", "SMS"] {
                let child = format!("/org/freedesktop/ModemManager1/{kind}/7");
                let children = Children::from([(
                    child.into(),
                    (u32::from(r.key.slot.number()), r.key.generation, false),
                )]);
                assert!(!same_idle_pair(&current, &lines, &children, &empty));
                assert!(!same_idle_pair(&current, &lines, &empty, &children));
                assert_eq!(
                    same_idle_pair(&current, &lines, &children, &children),
                    kind == "SMS"
                );
                let mut pending = children.clone();
                pending.values_mut().next().unwrap().2 = true;
                assert!(!same_idle_pair(&current, &lines, &pending, &pending));
                let mut replaced = children.clone();
                replaced.values_mut().next().unwrap().1 += 1;
                assert!(!same_idle_pair(&current, &lines, &replaced, &children));
            }
        }
        current
            .get_mut(&Slot::One)
            .unwrap()
            .view
            .properties
            .get_mut(OF_USSD)
            .unwrap()
            .insert("State", model::Field::Text("active".into()));
        assert!(!same_idle_pair(&current, &lines, &empty, &empty));
    }

    #[test]
    fn paired_invoke_requires_the_published_composition_after_an_unrelated_change() {
        use provider::tests::roster;
        let current = roster([Some(1), Some(1)]);
        let start: Lines = current
            .values()
            .map(|r| {
                (
                    r.view.modem.clone(),
                    (r.view.sim.clone(), u32::from(r.key.slot.number()), 1, 71),
                )
            })
            .collect();
        assert!(published_pair(&current, &start));
        for slot in Slot::ALL {
            let mut authority = start.clone();
            let modem = &current[&slot].view.modem;
            let (sim, physical, _, flags) = authority.remove(modem).unwrap();
            assert!(!published_pair(&current, &authority));
            authority.insert(modem.clone(), (sim.clone(), physical, 2, flags));
            assert!(!published_pair(&current, &authority));
            let mut generations = [Some(1); 2];
            generations[slot.number() as usize - 1] = Some(2);
            let replaced = roster(generations);
            assert!(published_pair(&replaced, &authority));
            assert!(!published_pair(&replaced, &start));
            authority.insert(modem.clone(), (sim.clone(), 3 - physical, 2, flags));
            assert!(!published_pair(&replaced, &authority));
            authority.insert(
                modem.clone(),
                (
                    "/org/freedesktop/ModemManager1/SIM/77".into(),
                    physical,
                    2,
                    flags,
                ),
            );
            assert!(!published_pair(&replaced, &authority));
            generations[slot.number() as usize - 1] = Some(0);
            authority.insert(modem.clone(), (sim, physical, 0, flags));
            assert!(!published_pair(&roster(generations), &authority));
        }
    }

    #[test]
    fn selected_mm_cannot_be_probed_for_private_voice_operations() {
        // MM service builds omit VoiceOperations and classify unknown
        // Authority1 requests as mutating. The .12 deny case must send
        // zero requests even if an unexpected peer would return all bits.
        for (read_only, supervised, trial) in [
            (false, true, false),
            (false, false, true),
            (true, false, false),
        ] {
            let mut requests = 0;
            let flags = voice_profile(read_only, supervised, trial, || {
                requests += 1;
                Some((1, 7))
            });
            assert_eq!((flags, requests), (0, 0));
        }
    }

    #[test]
    fn private_voice_requires_an_explicit_current_version_and_mask() {
        let mut probes = 0;
        for (profile, expected) in [
            (Some((1, 7)), 7),
            (None, 0),
            (Some((1, 1)), 1),
            (Some((1, 2)), 2),
            (Some((1, 4)), 4),
            (Some((1, 9)), 0),
            (Some((2, 7)), 0),
        ] {
            let flags = voice_profile(false, false, false, || {
                probes += 1;
                profile
            });
            assert_eq!(flags, expected);
        }
        assert_eq!(probes, 7);
    }
}
