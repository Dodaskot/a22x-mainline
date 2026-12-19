//! Project only live calls from the owning MM line. The MM object and
//! binding stay attached to every action. Reconstruction never issues a
//! command, and an unconfirmed Accept is not a transition to "active".
use super::*;
use dbus::arg::ArgType;
use std::collections::BTreeSet;

#[path = "voice_operations.rs"]
mod operations;
#[path = "voice_pending.rs"]
mod pending;
pub(super) use pending::{handles, Queue};

const MAX_CALL_OBJECTS: usize = 256;

type ActionResult<T> = std::result::Result<T, MethodErr>;

#[derive(Clone, PartialEq, Eq)]
struct Fields {
    state: &'static str,
    caller: String,
    multiparty: bool,
    emergency: bool,
    start_time: Option<String>,
}
impl Fields {
    fn observed(
        props: &Props,
        state: &'static str,
        numbers: &[String],
        old: Option<&Self>,
        now: impl FnOnce() -> Option<String>,
    ) -> Result<Self> {
        let caller = props
            .get("Number")
            .filter(|v| v.0.arg_type() == ArgType::String)
            .and_then(|v| v.0.as_str())
            .ok_or(Fail::Shape)?;
        if caller.len() > 256 || caller.chars().any(|c| c.is_control()) {
            return Err(Fail::Shape);
        }
        let multiparty = props
            .get("Multiparty")
            .and_then(|v| v.0.as_any().downcast_ref::<bool>().copied())
            .ok_or(Fail::Shape)?;
        let outgoing = props
            .get("Direction")
            .and_then(|v| v.0.as_any().downcast_ref::<i32>())
            == Some(&2);
        let emergency = outgoing && !caller.is_empty() && numbers.iter().any(|n| n == caller);
        let start_time = old.and_then(|f| f.start_time.clone()).or_else(|| {
            if state == "active" {
                now()
            } else {
                None
            }
        });
        Ok(Self {
            start_time,
            state,
            caller: caller.to_owned(),
            multiparty,
            emergency,
        })
    }

    fn props(&self) -> Props {
        let mut properties = Props::from([
            ("State".into(), value(self.state.to_owned())),
            ("Name".into(), value(String::new())),
            ("LineIdentification".into(), value(self.caller.clone())),
            ("Multiparty".into(), value(self.multiparty)),
            ("Emergency".into(), value(self.emergency)),
        ]);
        if let Some(time) = &self.start_time {
            properties.insert("StartTime".into(), value(time.clone()));
        }
        properties
    }
}

struct Call {
    path: ObjectPath,
    key: Binding,
    radio: ObjectPath,
    fields: Fields,
    submitted: bool,
    operation_pending: bool,
    release_sent: bool,
    release_accepted: bool,
}
enum Disconnect {
    Local(Message),
    AwaitAck,
    Unknown,
}

impl Call {
    fn terminal(props: &Props) -> bool {
        props
            .get("State")
            .and_then(|v| v.0.as_any().downcast_ref::<i32>())
            == Some(&7)
    }

    fn release_end(&self, bound: Option<(Binding, bool)>, props: &Props) -> bool {
        self.release_sent
            && bound.map(|(key, _)| key) == Some(self.key)
            && Self::terminal(props)
            && props
                .get("StateReason")
                .and_then(|v| v.0.as_any().downcast_ref::<i32>())
                == Some(&4)
    }

    fn local_reason(&self) -> Message {
        signal(&self.path, OF_CALL, "DisconnectReason").append1("local".to_owned())
    }

    fn disconnect(
        &self,
        bound: Option<(Binding, bool)>,
        props: &Props,
        waiting: impl FnOnce() -> bool,
    ) -> Disconnect {
        // D18 set local at request time, even on a failed HangupAll. Only
        // the accepted target with MM TERMINATED on this binding qualifies.
        if !self.release_end(bound, props) {
            return Disconnect::Unknown;
        }
        if self.release_accepted {
            Disconnect::Local(self.local_reason())
        } else if waiting() {
            Disconnect::AwaitAck
        } else {
            Disconnect::Unknown
        }
    }
}
#[derive(Default)]
pub struct Calls {
    items: BTreeMap<ObjectPath, Call>,
}
impl Calls {
    fn get_properties(&self, key: Binding, request: &Message) -> Reply {
        let path = request.path().ok_or_else(invalid)?;
        Ok(request
            .method_return()
            .append1(self.properties(key, &path)?))
    }

    fn properties(&self, key: Binding, path: &str) -> ActionResult<Props> {
        self.items
            .values()
            .find(|c| c.key == key && c.path == path)
            .map(|c| c.fields.props())
            .ok_or_else(unavailable)
    }

    fn arm_control(
        &mut self,
        source: &ObjectPath,
        key: Binding,
        method: &'static str,
        release: bool,
    ) -> ActionResult<pending::Step> {
        let step = pending::Step::control(self, key, method, source, None)?;
        let item = self.items.get_mut(source).ok_or_else(unavailable)?;
        if item.release_sent || item.submitted && !release {
            return Err(of_error(Error::InProgress));
        }
        item.submitted = true;
        item.release_sent = method == "Hangup";
        Ok(step)
    }
    pub(super) fn on_line(&self, key: Binding) -> bool {
        self.items.values().any(|call| call.key == key)
    }
    pub fn children(&self, key: Binding) -> Vec<String> {
        self.items
            .values()
            .filter(|c| c.key == key)
            .map(|c| c.path.rsplit('/').next().unwrap().to_string())
            .collect()
    }
    pub fn contains(&self, key: Binding, path: &str) -> bool {
        self.items.values().any(|c| c.key == key && c.path == path)
    }
    fn remove(
        &mut self,
        path: &ObjectPath,
        mut emit: impl FnMut(Message) -> Result<()>,
    ) -> Result<Option<Binding>> {
        let Some(call) = self.items.remove(path) else {
            return Ok(None);
        };
        emit(
            signal(&call.path, OF_CALL, "PropertyChanged")
                .append2("State", value("disconnected".to_owned())),
        )?;
        emit(signal(&call.radio, OF_VOICE, "CallRemoved").append1(call.path))?;
        Ok(Some(call.key))
    }

    fn terminated(
        &mut self,
        work: &mut Queue,
        path: &ObjectPath,
        key: Binding,
        bound: Option<(Binding, bool)>,
        props: &Props,
        mut emit: impl FnMut(Message) -> Result<()>,
    ) -> Result<Option<Binding>> {
        // A terminal observation cannot retire a reused path on a new SIM.
        if self.items.get(path).is_some_and(|call| call.key != key) {
            return Ok(None);
        }
        if bound == Some((key, false)) && Call::terminal(props) {
            work.settled(key, path);
        }
        let Some(call) = self.items.get(path) else {
            return Ok(None);
        };
        match call.disconnect(bound, props, || {
            work.awaiting_release(key, path, &call.path)
        }) {
            Disconnect::Local(event) => emit(event)?,
            Disconnect::AwaitAck => return Ok(None),
            Disconnect::Unknown => (),
        }
        self.remove(path, emit)
    }

    fn hold_release(
        &self,
        work: &mut Queue,
        path: &ObjectPath,
        key: Binding,
        bound: Option<(Binding, bool)>,
        props: &Props,
    ) -> bool {
        let held = self
            .items
            .get(path)
            .is_some_and(|call| call.key == key && call.release_end(bound, props));
        if held && bound == Some((key, false)) {
            // Delay only the public signals. A settled MM child can still
            // resolve an earlier uncertain Start, exactly as in terminated.
            work.settled(key, path);
        }
        held
    }
    pub fn withdraw(&mut self, bus: &Endpoint, radio: &Radio) -> Result<()> {
        let retired: Vec<_> = self
            .items
            .iter()
            .filter(|(_, call)| call.key == radio.key)
            .map(|(p, _)| p.clone())
            .collect();
        for path in retired {
            self.remove(&path, |event| send(bus, event))?;
        }
        Ok(())
    }
}

fn number_valid(number: &str) -> bool {
    let core = number.strip_prefix('+').unwrap_or(number);
    (1..=80).contains(&core.len())
        && core
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'#'))
}

fn read_only(iface: &str, method: &str) -> bool {
    matches!(
        (iface, method),
        (OF_CALL, "GetProperties") | (OF_VOICE, "GetCalls" | "GetProperties")
    )
}

fn state(code: i64) -> Result<Option<&'static str>> {
    Ok(Some(match code {
        0 | 7 => return Ok(None),
        1 => "dialing",
        2 => "alerting",
        3 => "incoming",
        4 => "active",
        5 => "held",
        6 => "waiting",
        _ => return Err(Fail::Shape),
    }))
}

impl Bridge<'_> {
    fn call_list(&self, modem: &str) -> ActionResult<Vec<ObjectPath>> {
        let proxy = crate::pinned::proxy(self.bus, self.peer.owner, modem);
        let (paths,): (Vec<ObjectPath>,) =
            proxy.method_call(VOICE, "ListCalls", ()).map_err(remote)?;
        if paths.len() > MAX_CALL_OBJECTS
            || paths
                .iter()
                .any(|p| !p.starts_with("/org/freedesktop/ModemManager1/Call/"))
        {
            return Err(unavailable());
        }
        Ok(paths)
    }

    fn remove_call(&mut self, path: &ObjectPath) -> Result<()> {
        let removed = self.calls.remove(path, |event| send(self.bus, event))?;
        self.close_projection(removed)
    }

    fn close_projection(&mut self, removed: Option<Binding>) -> Result<()> {
        let Some(key) = removed else {
            return Ok(());
        };
        if let Some(line) = self.radios.get_mut(&key.slot).filter(|r| r.key == key) {
            if !line.view.registered && !self.calls.on_line(key) {
                send(self.bus, line.end_voice_projection()?)?;
            }
        }
        Ok(())
    }

    pub fn reconcile_calls(&mut self) -> Result<()> {
        // ListCalls is an inventory. It must not be used to Start any draft.
        let mut current = BTreeSet::new();
        for line in self
            .radios
            .values()
            .filter(|r| r.view.properties.contains_key(OF_VOICE))
        {
            for path in self.call_list(&line.view.modem).map_err(|_| Fail::Read)? {
                if !current.insert(path) {
                    return Err(Fail::Shape);
                }
            }
        }
        let removed: Vec<_> = self
            .calls
            .items
            .keys()
            .filter(|p| !current.contains(*p))
            .cloned()
            .collect();
        for path in removed {
            self.remove_call(&path)?
        }
        for path in current {
            self.update_call(path)?
        }
        Ok(())
    }

    pub fn voice_signal(&mut self, message: &Message) -> Result<()> {
        let path = message.read1::<ObjectPath>().map_err(|_| Fail::Shape)?;
        if !path.starts_with("/org/freedesktop/ModemManager1/Call/") {
            return Err(Fail::Shape);
        }
        let Some(radio) = self
            .radios
            .values()
            .find(|r| message.path().as_deref() == Some(&*r.view.modem))
        else {
            return Ok(());
        };
        let prior = self.calls.items.get(&path);
        if prior.is_some_and(|c| c.key != radio.key)
            || (message.member().as_deref() == Some("CallDeleted") && prior.is_none())
        {
            return Ok(());
        }
        // A repeated Add can announce a late caller ID. A queued Delete can
        // already be stale. Re-read the same MM object on the emitting line.
        self.refresh_call(path, Some(radio.key))
    }

    pub fn call_changed(&mut self, message: &Message) -> Result<()> {
        let path = message.path().ok_or(Fail::Shape)?.into_static();
        let (_, changed, invalidated) = message
            .read3::<String, Props, Vec<String>>()
            .map_err(|_| Fail::Shape)?;
        // The reply to Start/Accept/Hangup reads back the live object.
        // Signals queued during that round-trip often describe exactly the
        // same state. Discard only proven no-ops, never apply a signal as
        // authority for an operation or a changed field.
        // Direction also participates in the public Emergency property.
        if changed.contains_key("Direction")
            || invalidated.iter().any(|key| {
                matches!(
                    key.as_str(),
                    "State" | "Number" | "Multiparty" | "Direction"
                )
            })
        {
            return self.update_call(path);
        }
        let previous = self.calls.items.get(&path).map(|call| &call.fields);
        if let Some(value) = changed.get("State") {
            let code = value
                .0
                .as_any()
                .downcast_ref::<i32>()
                .copied()
                .ok_or(Fail::Shape)?;
            let current = state(i64::from(code))?;
            if previous.map(|p| p.state) != current {
                return self.update_call(path);
            }
            if current.is_none() {
                // Both Draft and Terminated are hidden. The first public
                // state may never arrive for a short-lived outgoing call.
                // The signal prompts a bound read, never a settlement.
                if let Some(key) = self.voice_work.terminal_probe(&path, code) {
                    return self.refresh_call(path, Some(key));
                }
                return Ok(());
            }
        }
        if let Some(value) = changed.get("Number") {
            let number = value
                .0
                .as_any()
                .downcast_ref::<String>()
                .ok_or(Fail::Shape)?;
            if previous.map(|p| &p.caller) != Some(number) {
                return self.update_call(path);
            }
        }
        if let Some(value) = changed.get("Multiparty") {
            let flag = value
                .0
                .as_any()
                .downcast_ref::<bool>()
                .copied()
                .ok_or(Fail::Shape)?;
            if previous.map(|p| p.multiparty) != Some(flag) {
                return self.update_call(path);
            }
        }
        Ok(())
    }

    pub fn update_call(&mut self, path: ObjectPath) -> Result<()> {
        self.refresh_call(path, None)
    }

    fn refresh_call(&mut self, path: ObjectPath, source: Option<Binding>) -> Result<()> {
        self.read_call(path, source, None)
    }

    fn read_call(
        &mut self,
        path: ObjectPath,
        source: Option<Binding>,
        release_end: Option<&mut bool>,
    ) -> Result<()> {
        if !path.starts_with("/org/freedesktop/ModemManager1/Call/") {
            return Err(Fail::Shape);
        }
        let Some((key, _)) = self.call_binding(&path, None)? else {
            return self.remove_call(&path);
        };
        if source.is_some_and(|expected| key != expected) {
            // Stale notifications are ignorable. A release readback for
            // another binding must invalidate this acknowledgement.
            if release_end.is_some() {
                return Err(Fail::Stale);
            }
            return Ok(());
        }
        let Some(radio) = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key && r.view.properties.contains_key(OF_VOICE))
        else {
            return self.remove_call(&path);
        };
        // A retained manager during an unknown registration interval
        // is solely for updating objects already visible on this binding.
        if !radio.view.registered && !self.calls.items.get(&path).is_some_and(|c| c.key == key) {
            return Ok(());
        }
        let proxy = crate::pinned::proxy(self.bus, self.peer.owner, &path);
        let (props,): (Props,) = match proxy.method_call(PROPS, "GetAll", (CALL,)) {
            Ok(values) => values,
            Err(error)
                if error.name() == Some("org.freedesktop.DBus.Error.UnknownObject")
                    && self.call_binding(&path, Some(radio))?.is_none() =>
            {
                return self.remove_call(&path);
            }
            Err(_) => return Err(Fail::Read),
        };
        let code = props
            .get("State")
            .filter(|v| v.0.arg_type() == ArgType::Int32)
            .and_then(|v| v.0.as_i64())
            .ok_or(Fail::Shape)?;
        let Some(state) = state(code)? else {
            let bound = if code == 7 {
                self.call_binding(&path, Some(radio))?
            } else {
                None
            };
            // A successful reply still needs its post-read target, owner
            // and deadline checks. Keep this terminal observation private
            // until those checks finish in the same synchronous callback.
            if let Some(end) = release_end {
                *end = self
                    .calls
                    .hold_release(&mut self.voice_work, &path, key, bound, &props);
                if *end {
                    return Ok(());
                }
            }
            let removed = self.calls.terminated(
                &mut self.voice_work,
                &path,
                key,
                bound,
                &props,
                |event| send(self.bus, event),
            )?;
            return self.close_projection(removed);
        };
        let Some(model::Field::List(numbers)) =
            radio.view.properties[OF_VOICE].get("EmergencyNumbers")
        else {
            return Err(Fail::Shape);
        };
        let old = self
            .calls
            .items
            .get(&path)
            .filter(|item| item.key == key)
            .map(|item| &item.fields);
        let fields = Fields::observed(&props, state, numbers, old, timestamp::now)?;
        let listed = self.calls.items.contains_key(&path)
            || self
                .call_list(&radio.view.modem)
                .map_err(|_| Fail::Read)?
                .contains(&path);
        // GetAll and ListCalls can straddle a card change. Revalidate
        // before publishing both a new call and changes to an existing
        // call. A withdrawn object is never forwarded to the next card.
        let Some((_, pending)) = self.call_binding(&path, Some(radio))? else {
            return self.remove_call(&path);
        };
        if !listed {
            return Err(Fail::Shape);
        }
        if let Some(previous) = self.calls.items.get_mut(&path) {
            if previous.key != key {
                return Err(Fail::Stale);
            }
            let old = &previous.fields;
            for (name, changed, value) in [
                ("State", old.state != state, value(state.to_owned())),
                (
                    "LineIdentification",
                    old.caller != fields.caller,
                    value(fields.caller.clone()),
                ),
                (
                    "Multiparty",
                    old.multiparty != fields.multiparty,
                    value(fields.multiparty),
                ),
                (
                    "Emergency",
                    old.emergency != fields.emergency,
                    value(fields.emergency),
                ),
            ] {
                if changed {
                    send(
                        self.bus,
                        signal(&previous.path, OF_CALL, "PropertyChanged").append2(name, value),
                    )?
                }
            }
            if let Some(time) = fields
                .start_time
                .as_ref()
                .filter(|_| old.start_time.is_none())
            {
                send(
                    self.bus,
                    signal(&previous.path, OF_CALL, "PropertyChanged")
                        .append2("StartTime", value(time.clone())),
                )?;
            }
            previous.operation_pending &= old.state == state;
            previous.submitted = pending || previous.submitted && old.state == state;
            previous.fields = fields;
            return Ok(());
        }
        if self.calls.items.len() >= MAX_CALL_OBJECTS {
            return Err(Fail::Shape);
        }
        let source = radio.path();
        let exported = self
            .next_path(&source, "voicecall")
            .map_err(|_| Fail::Shape)?;
        send(
            self.bus,
            signal(&source, OF_VOICE, "CallAdded").append2(exported.clone(), fields.props()),
        )?;
        self.calls.items.insert(
            path,
            Call {
                key,
                radio: source,
                path: exported,
                fields,
                submitted: pending,
                operation_pending: false,
                release_sent: false,
                release_accepted: false,
            },
        );
        Ok(())
    }
}

trait ControlPort: pending::DialPort {
    fn control_line(
        &self,
        key: Binding,
        source: &ObjectPath,
        member: &str,
    ) -> ActionResult<(ObjectPath, bool)>;
    fn controls(&mut self) -> &mut Calls;
    fn issue(
        &mut self,
        key: Binding,
        source: &ObjectPath,
        member: &'static str,
    ) -> ActionResult<u32>;

    // The single-target authority cannot bind the other leg of a pair.
    // Reject locally before latching a submission. An ended call may still
    // be listed, and an unstarted draft need not have an oFono object yet.
    // MM independently enforces the same rule on its final snapshot.
    fn single_call_inventory(&self, source: &ObjectPath, modem: &str) -> ActionResult<()> {
        self.inventory(Some((source, modem))).map(|_| ())
    }

    fn listed_on(&self, modem: &ObjectPath) -> ActionResult<Vec<ObjectPath>> {
        let mut paths = Vec::new();
        self.visit(|owner, path| {
            if owner == modem {
                paths.push(path);
            }
            Ok(())
        })?;
        Ok(paths)
    }

    fn begin_control(
        &mut self,
        request: &Message,
        key: Binding,
    ) -> ActionResult<Option<(pending::Step, u32)>> {
        let (queue, calls) = self.published();
        let path = request.path().ok_or_else(invalid)?;
        let method = request.member().ok_or_else(invalid)?;
        let (source, action) = match (request.interface().as_deref(), &*method) {
            (Some(OF_VOICE), "HangupAll") => {
                let Some(target) = queue.hangup_all_target(calls, key)? else {
                    pending::confirm_empty_hangup(
                        key,
                        |binding| self.line(binding, None),
                        |modem| self.listed_on(modem),
                        |path| self.read_i32(path, "State"),
                    )?;
                    return Ok(None);
                };
                target
            }
            (Some(OF_CALL), "Answer" | "Hangup") => {
                queue.control_target(calls, key, &path, &method)?
            }
            _ => return Err(invalid()),
        };
        let line = self.control_line(key, &source, action)?;
        self.single_call_inventory(&source, &line.0)?;
        // A CallAdded/PropertiesChanged may still be queued. ListCalls
        // proves membership only. A now-waiting leg must not turn Answer
        // into a two-call operation, or be selected by HangupAll.
        if action == "Accept" && self.read_i32(&source, "Direction")? != 1 {
            return Err(unavailable());
        }
        match (&*method, self.read_i32(&source, "State")?) {
            ("Answer", 3) | ("Hangup", 1..=6) | ("HangupAll", 1..=5) => (),
            _ => return Err(unavailable()),
        }
        if self.control_line(key, &source, action)? != line {
            return Err(unavailable());
        }
        let step = self.controls().arm_control(&source, key, action, line.1)?;
        let serial = self.issue(key, &source, action)?;
        Ok(Some((step, serial)))
    }
}

impl ControlPort for Bridge<'_> {
    fn listed_on(&self, modem: &ObjectPath) -> ActionResult<Vec<ObjectPath>> {
        // An empty HangupAll only concerns this line. Do not query or
        // depend on ListCalls on a different SIM.
        self.call_list(modem)
    }

    fn control_line(
        &self,
        key: Binding,
        source: &ObjectPath,
        member: &str,
    ) -> ActionResult<(ObjectPath, bool)> {
        let radio = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key)
            .ok_or_else(unavailable)?;
        // A terminal release is distinct from repeating Accept. Only a
        // binding-aware owner can allow Hangup on an unanswered receipt.
        let release = member == "Hangup" && radio.release_after_answer;
        let modem = self.check(
            key,
            if release { "release" } else { "control" },
            Some(source),
        )?;
        Ok((modem, release))
    }
    fn controls(&mut self) -> &mut Calls {
        &mut self.calls
    }
    fn issue(
        &mut self,
        key: Binding,
        source: &ObjectPath,
        member: &'static str,
    ) -> ActionResult<u32> {
        self.defer_control(key, source, member, None)
    }
}

impl Bridge<'_> {
    pub fn voice_call(
        &mut self,
        request: &Message,
        key: Binding,
        iface: &str,
        method: &str,
    ) -> Reply {
        let radio = &self.radios[&key.slot];
        if !radio.view.registered && !read_only(iface, method) {
            return Err(unavailable());
        }
        match (iface, method) {
            (OF_VOICE, "GetProperties") => Ok(request
                .method_return()
                .append1(radio.view.map(OF_VOICE).ok_or_else(unavailable)?)),
            (OF_VOICE, "GetCalls") => {
                let calls: Vec<_> = self
                    .calls
                    .items
                    .values()
                    .filter(|c| c.key == key)
                    .map(|c| (c.path.clone(), c.fields.props()))
                    .collect();
                Ok(request.method_return().append1(calls))
            }
            (OF_CALL, "GetProperties") => self.calls.get_properties(key, request),
            _ => Err(of_error(Error::Unsupported)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_call_has_no_commands_and_never_moves_to_another_line() {
        for iface in [OF_VOICE, OF_CALL] {
            for &(method, _, _) in methods(iface) {
                assert_eq!(
                    read_only(iface, method),
                    matches!(method, "GetProperties" | "GetCalls"),
                    "{iface}.{method}"
                );
            }
        }
        let key = Binding {
            slot: Slot::Two,
            generation: 4,
        };
        let call = Call {
            key,
            path: "/a22x_sim2_m4_g4/voicecall1_1".into(),
            radio: "/a22x_sim2_m4_g4".into(),
            fields: Fields {
                state: "incoming",
                caller: String::new(),
                emergency: false,
                multiparty: false,
                start_time: None,
            },
            submitted: false,
            operation_pending: false,
            release_sent: false,
            release_accepted: false,
        };
        let mut calls = Calls::default();
        assert!(!calls.on_line(key));
        calls
            .items
            .insert("/org/freedesktop/ModemManager1/Call/1".into(), call);
        assert!(calls.on_line(key));
        assert!(!calls.on_line(Binding {
            slot: Slot::One,
            ..key
        }));
        assert!(!calls.on_line(Binding {
            generation: 5,
            ..key
        }));
    }

    #[test]
    fn canonical_number_shape() {
        for n in ["+15555550199", "*123#", "0", &"7".repeat(80)] {
            assert!(number_valid(n))
        }
        for n in ["", "+", "++12", "a123", "12\n34", "12 34", &"7".repeat(81)] {
            assert!(!number_valid(n))
        }
    }
    #[test]
    fn expose_only_live_states() {
        assert_eq!(state(0), Ok(None));
        assert_eq!(state(7), Ok(None));
        assert_eq!(state(5), Ok(Some("held")));
        assert_eq!(state(6), Ok(Some("waiting")));
        assert_eq!(state(8), Err(Fail::Shape));
    }
}
