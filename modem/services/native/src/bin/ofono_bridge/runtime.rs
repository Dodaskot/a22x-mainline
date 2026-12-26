use a22x_telephony::{
    subscription::{Binding, Slot},
    Error,
};
use contract::*;
use dbus::{blocking::Connection, channel::Sender, Message, MessageType, MethodErr};
use ownership::Peer;
use provider::{Radio, Radios};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[path = "../ofono_bridge/deferred.rs"]
mod deferred;
#[path = "../ofono_bridge/sim.rs"]
mod sim;
#[path = "../ofono_bridge/timestamp.rs"]
mod timestamp;

const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const OF_VOICE: &str = "org.ofono.VoiceCallManager";
const OF_CALL: &str = "org.ofono.VoiceCall";

const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const OF_MSG: &str = "org.ofono.MessageManager";
const OF_SMS: &str = "org.ofono.Message";
const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const OF_USSD: &str = "org.ofono.SupplementaryServices";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fail {
    Usage,
    Bus,
    Conflict,
    Owner,
    Read,
    Shape,
    Stale,
    NoModem,
    Send,
    #[cfg(feature = "ofono-owner")]
    #[allow(dead_code)]
    Policy,
    #[cfg(feature = "ofono-owner")]
    #[allow(dead_code)]
    Reconcile,
    #[cfg(feature = "ofono-owner")]
    #[allow(dead_code)]
    Store,
}
type Result<T> = std::result::Result<T, Fail>;

// D18 LONG bounds the outstanding method, not the earlier network verdict.
// The separate replay bridge keeps its original fixture timing.
fn action_limit() -> Duration {
    Duration::from_secs(if gate::Policy::TEST { 31 } else { 120 })
}

fn remote_error(message: &Message) -> Option<dbus::Error> {
    if message.msg_type() != MessageType::Error {
        return None;
    }
    // Keep only the D-Bus error code when deciding a public outcome.
    message.duplicate().ok()?.as_result().err()
}

struct Bridge<'a> {
    bus: &'a Endpoint,
    peer: Peer<'a>,
    radios: Radios,
    view_unsettled: bool,
    high: [u64; 2],
    sequence: u64,
    instance: u32,
    messages: sms::Messages,
    calls: voice::Calls,
    voice_work: voice::Queue,
    ussd: ussd::Session,
    deferred: deferred::Queue,
}

fn of_error(error: Error) -> MethodErr {
    (
        format!("org.ofono.Error.{}", error.ofono()),
        "operation unavailable",
    )
        .into()
}
fn unavailable() -> MethodErr {
    of_error(Error::WrongState)
}
fn remote(error: dbus::Error) -> MethodErr {
    // Never log or relay arbitrary service messages.
    let code = error
        .name()
        .unwrap_or("")
        .strip_prefix("org.freedesktop.ModemManager1.Error.Core.")
        .unwrap_or("");
    of_error(match code {
        "Unauthorized" => return ("org.ofono.Error.AccessDenied", "operation denied").into(),
        "Aborted" => Error::Aborted,
        "InvalidArgs" => Error::InvalidArgs,
        "WrongState" => Error::WrongState,
        "Unsupported" => Error::Unsupported,
        "InProgress" => Error::InProgress,
        "NotFound" => Error::NotFound,
        "Timeout" => Error::Timeout,
        _ => Error::Rejected,
    })
}

fn methods(interface: &str) -> &'static [Method] {
    match interface {
        OF_VOICE => &[
            ("GetProperties", "", "a{sv}"),
            ("GetCalls", "", "a(oa{sv})"),
            ("Dial", "s s", "o"),
            ("DialLast", "", "o"),
            ("DialMemory", "s s", "o"),
            ("ReleaseAndSwap", "", ""),
            ("HangupAll", "", ""),
            ("SendTones", "s", ""),
            ("HoldAndAnswer", "", ""),
            ("ReleaseAndAnswer", "", ""),
            ("SwapCalls", "", ""),
            ("Transfer", "", ""),
            ("PrivateChat", "o", "ao"),
            ("CreateMultiparty", "", "ao"),
            ("HangupMultiparty", "", ""),
        ],
        OF_CALL => &[
            ("GetProperties", "", "a{sv}"),
            ("Answer", "", ""),
            ("Hangup", "", ""),
            ("Deflect", "s", ""),
        ],
        OF_MSG => &[
            ("GetProperties", "", "a{sv}"),
            ("SetProperty", "s v", ""),
            ("GetMessages", "", "a(oa{sv})"),
            ("SendMessage", "s s", "o"),
        ],
        OF_SMS => &[("GetProperties", "", "a{sv}"), ("Cancel", "", "")],
        OF_USSD => &[
            ("GetProperties", "", "a{sv}"),
            ("Initiate", "s", "s v"),
            ("Respond", "s", "s"),
            ("Cancel", "", ""),
        ],
        _ => base_methods(interface),
    }
}
fn signals(interface: &str) -> &'static [Signal] {
    match interface {
        OF_VOICE => &[
            ("PropertyChanged", "s v"),
            ("CallAdded", "o a{sv}"),
            ("CallRemoved", "o"),
            ("BarringActive", "s"),
            ("Forwarded", "s"),
        ],
        OF_CALL => &[("PropertyChanged", "s v"), ("DisconnectReason", "s")],
        OF_MSG => &[
            ("PropertyChanged", "s v"),
            ("MessageAdded", "o a{sv}"),
            ("MessageRemoved", "o"),
            ("IncomingMessage", "s a{sv}"),
            ("ImmediateMessage", "s a{sv}"),
        ],
        OF_SMS => &[("PropertyChanged", "s v")],
        OF_USSD => &[
            ("PropertyChanged", "s v"),
            ("RequestReceived", "s"),
            ("NotificationReceived", "s"),
        ],
        _ => base_signals(interface),
    }
}

struct Endpoint {
    connection: Connection,
    policy: gate::Policy,
}
impl std::ops::Deref for Endpoint {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}
fn send(bus: &Endpoint, message: Message) -> Result<()> {
    bus.policy.publish(bus, message)
}

impl Bridge<'_> {
    fn next_path(&mut self, radio: &str, kind: &str) -> std::result::Result<ObjectPath, MethodErr> {
        self.sequence = self.sequence.checked_add(1).ok_or_else(unavailable)?;
        Ok(format!("{radio}/{kind}{}_{}", self.instance, self.sequence).into())
    }

    fn discover(
        &self,
        source: &str,
    ) -> std::result::Result<(Interfaces, Vec<String>, Option<Binding>), MethodErr> {
        let mut available = Interfaces::from([
            (INTROSPECT.to_owned(), Props::new()),
            (PEER.to_owned(), Props::new()),
        ]);
        let mut children = Vec::new();
        if source == "/" {
            available.insert(MANAGER.into(), Props::new());
            children.extend(self.radios.values().map(|r| r.path()[1..].to_string()));
            return Ok((available, children, None));
        }
        for radio in self.radios.values() {
            if radio.path() == source {
                for &name in radio.view.properties.keys() {
                    available.insert(name.to_owned(), Props::new());
                }
                children.extend(self.calls.children(radio.key));
                for (path, _) in self.messages.views(radio.key) {
                    children.push(path.rsplit('/').next().unwrap().to_string());
                }
                return Ok((available, children, Some(radio.key)));
            }
            if self.calls.contains(radio.key, source) {
                available.insert(OF_CALL.to_owned(), Props::new());
                return Ok((available, children, Some(radio.key)));
            }
            if self
                .messages
                .views(radio.key)
                .any(|(path, _)| **path == *source)
            {
                available.insert(OF_SMS.to_owned(), Props::new());
                return Ok((available, children, Some(radio.key)));
            }
        }
        Err(MethodErr::no_path(&ObjectPath::from(source.to_string())))
    }

    fn handle(&mut self, request: &Message) -> Reply {
        let path = request.path().ok_or_else(invalid)?;
        let iface = request.interface().ok_or_else(invalid)?;
        let method = request.member().ok_or_else(invalid)?;
        let (iface, method) = (&*iface, &*method);
        let (interfaces, children, binding) = self.discover(&path)?;
        if !interfaces.contains_key(iface) {
            return Err(MethodErr::no_interface(iface));
        }
        validate_with(request, iface, method, methods)?;
        let reply = request.method_return();
        match (iface, method) {
            (INTROSPECT, "Introspect") => {
                Ok(reply.append1(describe(&interfaces, &children, methods, signals)))
            }
            (PEER, "Ping") => Ok(reply),
            (MANAGER, "GetModems") => {
                let radios: Vec<_> = self
                    .radios
                    .values()
                    .map(|r| (r.path(), r.props()))
                    .collect();
                Ok(reply.append1(radios))
            }
            (OF_NETWORK, "GetOperators") => {
                // There are no scan results or operator objects in this profile.
                Ok(reply.append1(Vec::<(ObjectPath, Props)>::new()))
            }
            (
                OF_SIM,
                "SetProperty" | "EnterPin" | "ResetPin" | "ChangePin" | "LockPin" | "UnlockPin",
            ) => {
                let key = binding.ok_or_else(invalid)?;
                let radio = self
                    .radios
                    .get(&key.slot)
                    .filter(|r| r.key == key)
                    .ok_or_else(unavailable)?;
                Err(sim::control_error(request, method, &radio.view.sim))
            }
            (OF_MODEM, "SetProperty") => {
                let (name, requested) = request.read2::<&str, Value>().map_err(|_| invalid())?;
                match name {
                    "Lockdown" => return Err(of_error(Error::Unsupported)),
                    "Online" | "Powered" => (),
                    _ => return Err(of_error(Error::InvalidArgs)),
                }
                let requested = requested
                    .0
                    .as_any()
                    .downcast_ref::<bool>()
                    .ok_or_else(|| of_error(Error::InvalidArgs))?;
                let key = binding.ok_or_else(invalid)?;
                let fields = &self.radios[&key.slot].view.properties[OF_MODEM];
                // Modem power remains with the sole MM owner. Only an
                // idempotent request for the observed state can succeed.
                if fields.get(name) == Some(&model::Field::Flag(*requested)) {
                    Ok(reply)
                } else {
                    Err(of_error(Error::Unsupported))
                }
            }
            (OF_VOICE | OF_CALL, _) => {
                self.voice_call(request, binding.ok_or_else(invalid)?, iface, method)
            }
            (OF_MSG | OF_SMS, _) => {
                self.message_call(request, binding.ok_or_else(invalid)?, iface, method)
            }
            (_, "GetProperties") => {
                let fields = binding
                    .and_then(|b| self.radios.get(&b.slot))
                    .and_then(|r| r.view.map(iface))
                    .ok_or_else(unavailable)?;
                Ok(reply.append1(fields))
            }
            _ => Err(of_error(Error::Unsupported)),
        }
    }

    fn notify(&mut self, message: &Message) -> Result<()> {
        if message.sender().as_deref() != Some(self.peer.owner) {
            return Ok(());
        }
        match (message.interface().as_deref(), message.member().as_deref()) {
            (Some(EXT), Some("Changed")) if message.path().as_deref() == Some(ROOT) => {
                self.refresh()
            }
            (Some(OM), Some("InterfacesAdded" | "InterfacesRemoved"))
                if message.path().as_deref() == Some(ROOT) =>
            {
                self.refresh()
            }
            (Some(PROPS), Some("PropertiesChanged")) => {
                let name = message.read1::<String>().map_err(|_| Fail::Shape)?;
                match name.as_str() {
                    MODEM | SIM | REG => {
                        use provider::Relevance::*;
                        let path = message.path();
                        match provider::relevance(message) {
                            Refresh => self.refresh(),
                            Lte | LteStrength(_) if !self.keep_lte(path.as_deref())? => {
                                self.refresh()
                            }
                            Strength(value) | LteStrength(value) => {
                                self.strength(path.as_deref(), value)
                            }
                            Lte | None => Ok(()),
                        }
                    }
                    EXT => self.refresh(),
                    SMS => self.receive_update(message),
                    USSD => self.ussd_update(message),
                    CALL => self.call_changed(message),
                    _ => Ok(()),
                }
            }
            (Some(MESSAGING), Some("Added" | "Deleted")) => self.incoming(message),
            (Some(VOICE), Some("CallAdded" | "CallDeleted")) => self.voice_signal(message),
            _ => Ok(()),
        }
    }

    fn serve(&mut self) -> Result<()> {
        ownership::check(self.bus, &[OFONO], Some(&self.peer)).map_err(|_| Fail::Conflict)?;
        self.peer.watch(self.bus).map_err(|_| Fail::Owner)?;
        for rule in [
            format!("interface='{EXT}',path='{ROOT}',member='Changed'"),
            format!("interface='{OM}',path='{ROOT}'"),
            format!("interface='{PROPS}',member='PropertiesChanged',path_namespace='{ROOT}'"),
            format!("interface='{MESSAGING}',path_namespace='{ROOT}/Modem'"),
            format!("interface='{VOICE}',path_namespace='{ROOT}/Modem'"),
        ] {
            self.bus
                .add_match_no_cb(&format!(
                    "type='signal',sender='{}',{rule}",
                    self.peer.owner
                ))
                .map_err(|_| Fail::Bus)?;
        }
        self.bus.policy.prepare(self.bus, &self.peer)?;
        // The SIMs of a starting modem come and go. Nothing is published yet,
        // so wait for one coherent view within the unit's start limit.
        let limit = Instant::now() + Duration::from_secs(20);
        let initial = loop {
            // The admission reads the whole state once more. It can miss one
            // reply just like the view before it.
            let view = match self.snapshot() {
                Ok(view) if !view.is_empty() => self.bus.policy.admit(self.bus, &view).map(|()| view),
                other => other,
            };
            match view {
                Ok(view) if !view.is_empty() => break view,
                Err(Fail::Read | Fail::Stale) | Ok(_)
                    if !gate::Policy::TEST && Instant::now() < limit =>
                {
                    self.bus.policy.revalidate()?;
                    self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(_) => return Err(Fail::NoModem),
                Err(e) => return Err(e),
            }
        };
        ownership::claim(self.bus, &[OFONO], Some(&self.peer)).map_err(|_| Fail::Conflict)?;
        self.apply(initial)?;
        // SIM2 is read again soon after the start. If it leaves between the
        // view and its call list, read again as for any later change. This
        // unit is started once, so an exit here left the desktop without
        // telephony until the next boot.
        let listed = self.reconcile_calls();
        self.recover(listed)?;
        self.bus.channel().flush();
        let deadline = self
            .bus
            .policy
            .publication_limit()
            .map(|d| Instant::now() + d);
        println!("READY");
        loop {
            let mut wait = self
                .messages
                .wait()
                .min(self.voice_work.wait(Instant::now()))
                .min(self.ussd.wait())
                .min(self.deferred.wait(Instant::now()));
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(());
                }
                wait = wait.min(left);
            }
            let next = self
                .bus
                .channel()
                .blocking_pop_message(wait)
                .map_err(|_| Fail::Bus)?;
            if next.as_ref().is_some_and(|m| self.peer.lost(m)) {
                if let Some(reply) = self.voice_work.lost() {
                    send(self.bus, reply)?;
                }
                self.deferred.lost(self.bus)?;
                self.bus.channel().flush();
                return Err(Fail::Owner);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(());
            }
            self.bus.policy.revalidate()?;
            // Finish a prior publication only. A timeout below must still
            // get its own turn to publish the final State before removal.
            self.messages.remove_idle(self.bus, next.is_none())?;
            self.voice_idle(next.is_none())?;
            if let Some(reply) = self.voice_work.expire(Instant::now()) {
                send(self.bus, reply)?;
            }
            self.expire()?;
            self.ussd.expire(self.bus)?;
            self.deferred.expire(self.bus, Instant::now())?;
            if let Some(message) = next {
                if message.msg_type() == MessageType::MethodCall && !message.get_no_reply() {
                    if let Err(error) = self.bus.policy.authorize(self.bus, &message) {
                        send(self.bus, error.to_message(&message))?;
                        self.bus.channel().flush();
                        continue;
                    }
                }
                if message.msg_type() == MessageType::Signal {
                    self.bus.policy.update(self.bus, &message)?;
                }
                match message.msg_type() {
                    MessageType::MethodCall
                        if !message.get_no_reply() && voice::handles(&message) =>
                    {
                        match self.start_voice(&message) {
                            Ok(None) => (),
                            Ok(Some(reply)) => send(self.bus, reply)?,
                            Err(error) => send(self.bus, error.to_message(&message))?,
                        }
                    }
                    MessageType::MethodCall
                        if !message.get_no_reply() && deferred::handles(&message) =>
                    {
                        if let Err(error) = self.start_deferred(&message) {
                            send(self.bus, error.to_message(&message))?;
                        }
                    }
                    MessageType::MethodCall
                        if !message.get_no_reply()
                            && message.interface().as_deref() == Some(OF_USSD)
                            && matches!(
                                message.member().as_deref(),
                                Some("Initiate" | "Respond")
                            ) =>
                    {
                        if let Err(error) = self.start_ussd(&message) {
                            send(self.bus, error.to_message(&message))?;
                        }
                    }
                    MessageType::MethodCall if !message.get_no_reply() => {
                        let out = self
                            .handle(&message)
                            .unwrap_or_else(|e| e.to_message(&message));
                        send(self.bus, out)?;
                    }
                    MessageType::Signal => {
                        let result = self.notify(&message);
                        self.recover(result)?;
                    }
                    MessageType::MethodReturn | MessageType::Error
                        if !self.voice_reply(&message)? && !self.deferred_reply(&message)? =>
                    {
                        let result = self
                            .reply(&message)
                            .and_then(|()| self.ussd_reply(&message));
                        self.recover(result)?;
                    }
                    _ => (),
                }
            }
            self.bus.channel().flush();
        }
    }
}

fn start(connection: Connection, peer: Peer<'_>, policy: gate::Policy) -> Result<()> {
    let bus = Endpoint { connection, policy };
    let instance = bus
        .unique_name()
        .strip_prefix(":1.")
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or(Fail::Bus)?;
    Bridge {
        bus: &bus,
        peer,
        radios: BTreeMap::new(),
        view_unsettled: false,
        high: [0; 2],
        sequence: 0,
        instance,
        messages: sms::Messages::default(),
        calls: voice::Calls::default(),
        voice_work: voice::Queue::default(),
        ussd: ussd::Session::default(),
        deferred: deferred::Queue::default(),
    }
    .serve()
}
