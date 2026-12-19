//! oFono queues one object; the MM owner alone submits to the transport.
//! A successful Create is not a successful Send. No object is re-submitted.
use super::*;
use dbus::arg::{ArgType, Variant};

const MAX_RX: usize = 256;

pub struct Pending {
    pub path: ObjectPath,
    draft: ObjectPath,
    key: Binding,
    radio: ObjectPath,
    serial: u32,
    deadline: Instant,
}

impl Pending {
    fn finish(self, bus: &Endpoint, accepted: bool) -> Result<()> {
        let state = if accepted { "sent" } else { "failed" };
        send(
            bus,
            signal(&self.path, OF_SMS, "PropertyChanged").append2("State", value(state.to_owned())),
        )?;
        send(
            bus,
            signal(&self.radio, OF_MSG, "MessageRemoved").append1(self.path),
        )
    }
}

struct Incoming {
    key: Binding,
    delivered: bool,
}

#[derive(Default)]
pub struct Messages {
    pending: Option<Pending>,
    reports: [Option<Binding>; 2],
    incoming: BTreeMap<ObjectPath, Incoming>,
}
fn pending_props() -> Props {
    Props::from([("State".into(), value("pending".to_owned()))])
}
impl Messages {
    pub fn reports(&self, key: Binding) -> bool {
        self.reports[key.slot.number() as usize - 1] == Some(key)
    }
    pub fn pending(&self, key: Binding) -> Option<&Pending> {
        self.pending.as_ref().filter(|p| p.key == key)
    }
    pub fn wait(&self) -> Duration {
        self.pending.as_ref().map_or(Duration::from_secs(60), |p| {
            p.deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1))
        })
    }
    pub fn withdraw(&mut self, bus: &Endpoint, radio: &Radio) -> Result<()> {
        if self.pending(radio.key).is_some() {
            self.pending.take().unwrap().finish(bus, false)?;
        }
        self.reports[radio.key.slot.number() as usize - 1] = None;
        self.incoming.retain(|_, msg| msg.key != radio.key);
        Ok(())
    }
}

fn valid_destination(number: &str) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    (1..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

impl Bridge<'_> {
    pub fn message_call(
        &mut self,
        request: &Message,
        key: Binding,
        iface: &str,
        method: &str,
    ) -> Reply {
        let reply = request.method_return();
        let radio = &self.radios[&key.slot];
        match (iface, method) {
            (OF_SMS, "GetProperties") => Ok(reply.append1(pending_props())),
            (OF_SMS, "Cancel") => {
                Err(("org.ofono.Error.AccessDenied", "submission already started").into())
            }
            (OF_MSG, "GetProperties") => {
                Ok(reply.append1(radio.view.map(OF_MSG).ok_or_else(unavailable)?))
            }
            (OF_MSG, "GetMessages") => {
                let list: Vec<_> = self
                    .messages
                    .pending(key)
                    .map(|p| (p.path.clone(), pending_props()))
                    .into_iter()
                    .collect();
                Ok(reply.append1(list))
            }
            (OF_MSG, "SetProperty") => {
                let (name, Variant(report)) = request
                    .read2::<String, Variant<bool>>()
                    .map_err(|_| of_error(Error::InvalidArgs))?;
                if name != "UseDeliveryReports" {
                    return Err(of_error(Error::Unsupported));
                }
                self.check(key, "sms", None)?;
                if self.messages.reports(key) != report {
                    self.messages.reports[key.slot.number() as usize - 1] = report.then_some(key);
                    let radio = self.radios.get_mut(&key.slot).ok_or_else(unavailable)?;
                    radio
                        .view
                        .properties
                        .get_mut(OF_MSG)
                        .ok_or_else(unavailable)?
                        .insert("UseDeliveryReports", model::Field::Flag(report));
                    send(
                        self.bus,
                        signal(&radio.path(), OF_MSG, "PropertyChanged")
                            .append2(name, value(report)),
                    )
                    .map_err(|_| unavailable())?;
                }
                Ok(reply)
            }
            (OF_MSG, "SendMessage") => {
                let (number, text) = request.read2::<String, String>().map_err(|_| invalid())?;
                if !valid_destination(&number)
                    || text.is_empty()
                    || text.chars().count() > 255 * 153
                {
                    return Err(of_error(Error::InvalidArgs));
                }
                if self.messages.pending.is_some() {
                    return Err(of_error(Error::InProgress));
                }
                let path = radio.path();
                let modem = self.check(key, "submit", None)?;
                let fields = Props::from([
                    ("number".into(), value(number)),
                    ("text".into(), value(text)),
                    (
                        "delivery-report-request".into(),
                        value(self.messages.reports(key)),
                    ),
                ]);
                let proxy = crate::pinned::proxy(self.bus, self.peer.owner, &modem);
                let draft = self.create_mm(key, &modem, "Create", fields)?;
                let (list,): (Vec<ObjectPath>,) =
                    proxy.method_call(MESSAGING, "List", ()).map_err(remote)?;
                if !draft.starts_with("/org/freedesktop/ModemManager1/SMS/")
                    || !list.contains(&draft)
                    || self.check(key, "submit", Some(&draft))? != modem
                {
                    return Err(unavailable());
                }
                let output = self.next_path(&path, "message_")?;
                let serial = self.defer_mm(key, &draft, "Send", None)?;
                self.messages.pending = Some(Pending {
                    key,
                    path: output.clone(),
                    draft,
                    radio: path.clone(),
                    serial,
                    deadline: Instant::now() + Duration::from_secs(31),
                });
                send(
                    self.bus,
                    signal(&path, OF_MSG, "MessageAdded").append2(output.clone(), pending_props()),
                )
                .map_err(|_| unavailable())?;
                Ok(reply.append1(output))
            }
            _ => Err(of_error(Error::Unsupported)),
        }
    }

    pub fn reply(&mut self, message: &Message) -> Result<()> {
        if message.sender().as_deref() != Some(self.peer.owner) {
            return Ok(());
        }
        let Some(pending) = self
            .messages
            .pending
            .as_ref()
            .filter(|p| Some(p.serial) == message.get_reply_serial())
        else {
            return Ok(());
        };
        let accepted = message.msg_type() == MessageType::MethodReturn
            && gate::empty_reply(message)
            && self.check(pending.key, "sms", Some(&pending.draft)).is_ok();
        self.messages
            .pending
            .take()
            .unwrap()
            .finish(self.bus, accepted)
    }

    pub fn expire(&mut self) -> Result<()> {
        if self
            .messages
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            self.messages
                .pending
                .take()
                .unwrap()
                .finish(self.bus, false)?;
        }
        Ok(())
    }

    pub fn incoming(&mut self, message: &Message) -> Result<()> {
        let Some(radio) = self.radios.values().find(|r| {
            Some(&*r.view.modem) == message.path().as_deref()
                && r.view.properties.contains_key(OF_MSG)
        }) else {
            return Ok(());
        };
        let path = message.read1::<ObjectPath>().map_err(|_| Fail::Shape)?;
        if message.member().as_deref() == Some("Deleted") {
            if self
                .messages
                .incoming
                .get(&path)
                .is_some_and(|p| p.key == radio.key)
            {
                self.messages.incoming.remove(&path);
            }
            return Ok(());
        }
        let (_, received) = message
            .read2::<ObjectPath, bool>()
            .map_err(|_| Fail::Shape)?;
        if !received
            || !path.starts_with("/org/freedesktop/ModemManager1/SMS/")
            || self.messages.incoming.contains_key(&path)
        {
            return Ok(());
        }
        if self.messages.incoming.len() >= MAX_RX {
            return Err(Fail::Shape);
        }
        self.messages.incoming.insert(
            path.clone(),
            Incoming {
                key: radio.key,
                delivered: false,
            },
        );
        self.receive(&path)
    }

    pub fn receive_update(&mut self, message: &Message) -> Result<()> {
        let Some(path) = message.path() else {
            return Ok(());
        };
        self.receive(&path.into_static())
    }

    fn receive(&mut self, path: &ObjectPath) -> Result<()> {
        let Some(entry) = self.messages.incoming.get(path).filter(|p| !p.delivered) else {
            return Ok(());
        };
        let key = entry.key;
        // Historical MM messages may be intentionally unbound. Never
        // adopt a record for the current card or let it stop both lines.
        let Ok(modem) = self.check(key, "sms", Some(path)) else {
            self.messages.incoming.remove(path);
            return Ok(());
        };
        let proxy = crate::pinned::proxy(self.bus, self.peer.owner, &modem);
        let (list,): (Vec<ObjectPath>,) = proxy
            .method_call(MESSAGING, "List", ())
            .map_err(|_| Fail::Read)?;
        if !list.contains(path) {
            self.messages.incoming.remove(path);
            return Ok(());
        }
        let proxy = crate::pinned::proxy(self.bus, self.peer.owner, path);
        let (props,): (Props,) = proxy
            .method_call(PROPS, "GetAll", (SMS,))
            .map_err(|_| Fail::Read)?;
        let unsigned = |name| {
            props
                .get(name)
                .filter(|p| p.0.arg_type() == ArgType::UInt32)
                .and_then(|v| v.0.as_u64())
        };
        if unsigned("State") != Some(3) || unsigned("PduType") != Some(1) {
            return Ok(());
        }
        let field = |name| {
            props
                .get(name)
                .filter(|p| p.0.arg_type() == ArgType::String)
                .and_then(|v| v.0.as_str())
        };
        let Some(sender) = field("Number") else {
            return Err(Fail::Shape);
        };
        let Some(text) = field("Text") else {
            return Err(Fail::Shape);
        };
        if text.is_empty() || sender.len() > 256 || text.len() > 256 * 1024 {
            return Ok(());
        }
        let class = props
            .get("Class")
            .filter(|p| p.0.arg_type() == ArgType::Int32)
            .and_then(|p| p.0.as_i64());
        let kind = if class == Some(0) {
            "ImmediateMessage"
        } else {
            "IncomingMessage"
        };
        let fields = Props::from([("Sender".into(), value(sender.to_owned()))]);
        if self.check(key, "sms", Some(path)).is_err() {
            self.messages.incoming.remove(path);
            return Ok(());
        }
        self.messages.incoming.get_mut(path).unwrap().delivered = true;
        send(
            self.bus,
            signal(&self.radios[&key.slot].path(), OF_MSG, kind).append2(text.to_owned(), fields),
        )
    }
}
