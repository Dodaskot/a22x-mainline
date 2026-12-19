//! Project only live calls from the owning MM line. The MM object and
//! binding stay attached to every action. Reconstruction never issues a
//! command, and an unconfirmed Accept is not a transition to "active".
use super::*;
use dbus::arg::ArgType;
use std::collections::BTreeSet;

const MAX_CALL_OBJECTS: usize = 256;

type ActionResult<T> = std::result::Result<T, MethodErr>;

#[derive(Clone, PartialEq, Eq)]
struct Fields {
    state: &'static str,
    caller: String,
    multiparty: bool,
    emergency: bool,
}
impl Fields {
    fn props(&self) -> Props {
        Props::from([
            ("State".into(), value(self.state.to_owned())),
            ("LineIdentification".into(), value(self.caller.clone())),
            ("Multiparty".into(), value(self.multiparty)),
            ("Emergency".into(), value(self.emergency)),
        ])
    }
}

struct Call {
    path: ObjectPath,
    key: Binding,
    radio: ObjectPath,
    fields: Fields,
    submitted: bool,
    release_sent: bool,
}
#[derive(Default)]
pub struct Calls {
    items: BTreeMap<ObjectPath, Call>,
}
impl Calls {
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
    fn remove(&mut self, bus: &Endpoint, path: &ObjectPath) -> Result<()> {
        if let Some(call) = self.items.remove(path) {
            send(
                bus,
                signal(&call.path, OF_CALL, "PropertyChanged")
                    .append2("State", value("disconnected".to_owned())),
            )?;
            send(
                bus,
                signal(&call.radio, OF_VOICE, "CallRemoved").append1(call.path),
            )?;
        }
        Ok(())
    }
    pub fn withdraw(&mut self, bus: &Endpoint, radio: &Radio) -> Result<()> {
        let retired: Vec<_> = self
            .items
            .iter()
            .filter(|(_, call)| call.key == radio.key)
            .map(|(p, _)| p.clone())
            .collect();
        for path in retired {
            self.remove(bus, &path)?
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
            self.calls.remove(self.bus, &path)?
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
        if message.member().as_deref() == Some("CallDeleted") {
            if self
                .calls
                .items
                .get(&path)
                .is_some_and(|c| c.key == radio.key)
            {
                self.calls.remove(self.bus, &path)?;
            }
            return Ok(());
        }
        // A synchronous Start or a preceding PropertiesChanged can already
        // have announced this object. Updates arrive on its own interface.
        if !self.calls.items.contains_key(&path) {
            self.update_call(path)?;
        }
        Ok(())
    }

    pub fn call_changed(&mut self, message: &Message) -> Result<()> {
        let path = message.path().ok_or(Fail::Shape)?.into_static();
        let (_, changed, invalidated) = message
            .read3::<String, Props, Vec<String>>()
            .map_err(|_| Fail::Shape)?;
        // A synchronous Start/Accept/Hangup reads back the live object.
        // Signals queued during that round-trip often describe exactly the
        // same state. Discard only proven no-ops, never apply a signal as
        // authority for an operation or a changed field.
        if invalidated
            .iter()
            .any(|key| matches!(key.as_str(), "State" | "Number" | "Multiparty"))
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
        if !path.starts_with("/org/freedesktop/ModemManager1/Call/") {
            return Err(Fail::Shape);
        }
        let Some((key, _)) = self.call_binding(&path, None)? else {
            return self.calls.remove(self.bus, &path);
        };
        let Some(radio) = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key && r.view.properties.contains_key(OF_VOICE))
        else {
            return self.calls.remove(self.bus, &path);
        };
        let proxy = crate::pinned::proxy(self.bus, self.peer.owner, &path);
        let (props,): (Props,) = match proxy.method_call(PROPS, "GetAll", (CALL,)) {
            Ok(values) => values,
            Err(error)
                if error.name() == Some("org.freedesktop.DBus.Error.UnknownObject")
                    && self.call_binding(&path, Some(radio))?.is_none() =>
            {
                return self.calls.remove(self.bus, &path);
            }
            Err(_) => return Err(Fail::Read),
        };
        let code = props
            .get("State")
            .filter(|v| v.0.arg_type() == ArgType::Int32)
            .and_then(|v| v.0.as_i64())
            .ok_or(Fail::Shape)?;
        let Some(state) = state(code)? else {
            return self.calls.remove(self.bus, &path);
        };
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
        let Some(model::Field::List(numbers)) =
            radio.view.properties[OF_VOICE].get("EmergencyNumbers")
        else {
            return Err(Fail::Shape);
        };
        let emergency = numbers.iter().any(|n| n == caller);
        let fields = Fields {
            state,
            caller: caller.to_owned(),
            multiparty,
            emergency,
        };
        let listed = self.calls.items.contains_key(&path)
            || self
                .call_list(&radio.view.modem)
                .map_err(|_| Fail::Read)?
                .contains(&path);
        // GetAll and ListCalls can straddle a card change. Revalidate
        // before publishing both a new call and changes to an existing
        // call. A withdrawn object is never forwarded to the next card.
        let Some((_, pending)) = self.call_binding(&path, Some(radio))? else {
            return self.calls.remove(self.bus, &path);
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
                    old.caller != caller,
                    value(caller.to_owned()),
                ),
                (
                    "Multiparty",
                    old.multiparty != multiparty,
                    value(multiparty),
                ),
                ("Emergency", old.emergency != emergency, value(emergency)),
            ] {
                if changed {
                    send(
                        self.bus,
                        signal(&previous.path, OF_CALL, "PropertyChanged").append2(name, value),
                    )?
                }
            }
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
                release_sent: false,
            },
        );
        Ok(())
    }

    fn invoke_call(&mut self, source: &ObjectPath, key: Binding, method: &str) -> ActionResult<()> {
        let radio = self.radios.get(&key.slot).ok_or_else(unavailable)?;
        if key != radio.key || !self.call_list(&radio.view.modem)?.contains(source) {
            return Err(unavailable());
        }
        // A bound terminal release is distinct from repeating Accept.
        // On restart the owner, not a local guess, must distinguish an
        // unanswered call from one whose release result is still unknown.
        let release = method == "Hangup" && radio.release_after_answer;
        self.check(
            key,
            if release { "release" } else { "control" },
            Some(source),
        )?;
        if method != "Start" {
            let item = self
                .calls
                .items
                .get_mut(source)
                .filter(|c| c.key == key)
                .ok_or_else(unavailable)?;
            if item.release_sent || item.submitted && !release {
                return Err(of_error(Error::InProgress));
            }
            item.submitted = true;
            item.release_sent = method == "Hangup";
        }
        self.control_mm(key, source, method)?;
        // GetAll can still say incoming after Accept. The source must confirm
        // a state transition before that call can be answered again.
        self.update_call(source.clone()).map_err(|_| unavailable())
    }

    pub fn voice_call(
        &mut self,
        request: &Message,
        key: Binding,
        iface: &str,
        method: &str,
    ) -> Reply {
        let reply = request.method_return();
        let radio = &self.radios[&key.slot];
        match (iface, method) {
            (OF_VOICE, "GetProperties") => {
                Ok(reply.append1(radio.view.map(OF_VOICE).ok_or_else(unavailable)?))
            }
            (OF_VOICE, "GetCalls") => {
                let calls: Vec<_> = self
                    .calls
                    .items
                    .values()
                    .filter(|c| c.key == key)
                    .map(|c| (c.path.clone(), c.fields.props()))
                    .collect();
                Ok(reply.append1(calls))
            }
            (OF_VOICE, "Dial") => {
                let (number, clir) = request.read2::<String, String>().map_err(|_| invalid())?;
                if !number_valid(&number) {
                    return Err(of_error(Error::InvalidArgs));
                }
                match clir.as_str() {
                    "" | "default" => (),
                    "enabled" | "disabled" => return Err(of_error(Error::Unsupported)),
                    _ => return Err(of_error(Error::InvalidArgs)),
                }
                if !self.calls.items.is_empty() {
                    return Err(of_error(Error::InProgress));
                }
                let modem = self.check(key, "voice", None)?;
                let fields = Props::from([("number".into(), value(number))]);
                let draft = self.create_mm(key, &modem, "CreateCall", fields)?;
                self.invoke_call(&draft, key, "Start")?;
                let item = self
                    .calls
                    .items
                    .get(&draft)
                    .filter(|call| call.key == key)
                    .ok_or_else(unavailable)?;
                Ok(reply.append1(item.path.clone()))
            }
            (OF_VOICE, "HangupAll") => {
                let matching: Vec<_> = self
                    .calls
                    .items
                    .iter()
                    .filter(|(_, call)| call.key == key && call.fields.state != "waiting")
                    .map(|(source, _)| source.clone())
                    .collect();
                // Do not invoke a blanket idle-recovery command, or affect
                // calls on any other line. Multiparty control is unsupported.
                if matching.len() > 1 {
                    return Err(of_error(Error::Unsupported));
                }
                if let Some(path) = matching.first() {
                    self.invoke_call(path, key, "Hangup")?
                }
                Ok(reply)
            }
            (OF_CALL, _) => {
                let path = request.path().ok_or_else(invalid)?;
                let (source, call) = self
                    .calls
                    .items
                    .iter()
                    .find(|(_, c)| c.key == key && c.path == path)
                    .ok_or_else(unavailable)?;
                let action = match method {
                    "GetProperties" => return Ok(reply.append1(call.fields.props())),
                    "Answer" if call.fields.state == "incoming" => "Accept",
                    "Answer" => return Err(unavailable()),
                    "Hangup" => "Hangup",
                    _ => return Err(of_error(Error::Unsupported)),
                };
                self.invoke_call(&source.clone(), key, action)?;
                Ok(reply)
            }
            _ => Err(of_error(Error::Unsupported)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
