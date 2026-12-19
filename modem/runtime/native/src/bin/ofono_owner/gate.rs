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

impl Bridge<'_> {
    pub(super) fn grants(&self) -> Result<HashMap<ObjectPath, Grant>> {
        let (lines, _) = snapshot(self.bus, &self.peer)?;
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
            "sms" | "submit" => SMS_AVAILABLE,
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
        if self.bus.policy.prepared.is_some() {
            ownership::activation(self.bus).map_err(|_| unavailable())?;
            self.bus.policy.revalidate().map_err(|_| unavailable())?;
        }
        self.peer.verify(self.bus).map_err(|_| unavailable())?;
        let mut request = Message::new_method_call(self.peer.owner, ROOT, EXT, "Invoke")
            .map_err(|_| unavailable())?
            .append3(radio.view.modem.clone(), key.generation, target.clone())
            .append2(member, args);
        request.set_auto_start(false);
        Ok(request)
    }

    fn invoke(
        &self,
        key: Binding,
        path: &ObjectPath,
        member: &str,
        args: Vec<Value>,
    ) -> Action<Vec<Value>> {
        use dbus::blocking::BlockingSender;
        let message = self.envelope(key, path, member, args)?;
        let response = self
            .bus
            .send_with_reply_and_block(message, WAIT)
            .map_err(remote)?;
        current(self.bus, &self.peer, &response).map_err(|_| unavailable())?;
        results(&response).ok_or_else(unavailable)
    }

    pub(super) fn create_mm(
        &self,
        key: Binding,
        modem: &ObjectPath,
        member: &str,
        fields: Props,
    ) -> Action<ObjectPath> {
        let result = self.invoke(key, modem, member, vec![value(fields)])?;
        let [path] = result.as_slice() else {
            return Err(unavailable());
        };
        path.0
            .as_any()
            .downcast_ref::<ObjectPath>()
            .cloned()
            .ok_or_else(unavailable)
    }

    pub(super) fn control_mm(&self, key: Binding, path: &ObjectPath, member: &str) -> Action<()> {
        if self.invoke(key, path, member, vec![])?.is_empty() {
            Ok(())
        } else {
            Err(unavailable())
        }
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
pub(super) fn string_reply(message: &Message) -> Option<String> {
    let values = results(message)?;
    let [item] = values.as_slice() else {
        return None;
    };
    item.0.as_any().downcast_ref::<String>().cloned()
}
