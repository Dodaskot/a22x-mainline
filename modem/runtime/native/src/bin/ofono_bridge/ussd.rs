//! Map one owner-bound USSD session to oFono. Deferred replies contain
//! D-Bus addressing information only. Request text is neither retained
//! in the session nor copied to an unsolicited notification.
use super::*;
use dbus::arg::{ArgType, Variant};
use model::Field;

struct Pending {
    key: Binding,
    initiate: bool,
    serial: u32,
    deadline: Instant,
    reply: Message,
    failed: Message,
    terminated: Message,
    timed_out: Message,
}

#[derive(Default)]
pub struct Session {
    pending: Option<Pending>,
}

fn error(name: &'static str) -> MethodErr {
    (
        format!("org.ofono.Error.{name}"),
        "supplementary service unavailable",
    )
        .into()
}
pub(super) fn state(code: u64) -> Result<Option<&'static str>> {
    Ok(Some(match code {
        0 => return Ok(None),
        1 => "idle",
        2 => "active",
        3 => "user-response",
        _ => return Err(Fail::Shape),
    }))
}
impl Radio {
    fn ussd_state(&self) -> Option<&str> {
        match self.view.properties.get(OF_USSD)?.get("State")? {
            Field::Text(name) => Some(name),
            _ => None,
        }
    }
}

impl Session {
    pub fn wait(&self) -> Duration {
        self.pending.as_ref().map_or(Duration::from_secs(60), |p| {
            p.deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1))
        })
    }
    pub fn expire(&mut self, bus: &Endpoint) -> Result<()> {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            send(bus, self.pending.take().unwrap().timed_out)?;
        }
        Ok(())
    }
    pub fn withdraw(&mut self, bus: &Endpoint, key: Binding) -> Result<()> {
        if self.pending.as_ref().is_some_and(|p| p.key == key) {
            send(bus, self.pending.take().unwrap().terminated)?;
        }
        Ok(())
    }
}

// Service-control operations are outside the USSD-only profile. In
// particular, never forward card-management or identity controls as USSD.
fn recognize(text: &str, busy: bool) -> std::result::Result<(), MethodErr> {
    if text.ends_with('#') {
        let code = text
            .trim_start_matches(['*', '#'])
            .split(['*', '#'])
            .next()
            .unwrap_or("");
        if text.starts_with(['*', '#'])
            && matches!(
                code,
                "03" | "04"
                    | "042"
                    | "05"
                    | "052"
                    | "06"
                    | "21"
                    | "30"
                    | "31"
                    | "33"
                    | "35"
                    | "43"
                    | "61"
                    | "62"
                    | "67"
                    | "76"
                    | "77"
                    | "002"
                    | "004"
                    | "330"
                    | "331"
                    | "332"
                    | "333"
                    | "351"
                    | "353"
            )
        {
            return Err(of_error(Error::Unsupported));
        }
        return Ok(());
    }
    if text.len() <= 2
        && text.bytes().all(|c| c.is_ascii_digit())
        && (busy || text.len() != 2 || !text.starts_with('1'))
    {
        Ok(())
    } else {
        Err(error("NotRecognized"))
    }
}

impl Bridge<'_> {
    pub fn start_ussd(&mut self, req: &Message) -> std::result::Result<(), MethodErr> {
        let path = req.path().ok_or_else(invalid)?;
        let (available, _, binding) = self.discover(&path)?;
        if !available.contains_key(OF_USSD) {
            return Err(MethodErr::no_interface(OF_USSD));
        }
        let key = binding.ok_or_else(invalid)?;
        let method = req.member().ok_or_else(invalid)?;
        validate_with(req, OF_USSD, &method, methods)?;
        let initiate = &*method == "Initiate";
        let current = self.radios[&key.slot].ussd_state();
        if !initiate && current == Some("idle") {
            return Err(error("NotActive"));
        }
        if self.ussd.pending.is_some()
            || (initiate
                && self
                    .radios
                    .values()
                    .any(|r| matches!(r.ussd_state(), Some("active" | "user-response"))))
        {
            return Err(of_error(Error::InProgress));
        }
        if !initiate && current != Some("user-response") {
            return Err(error("NotActive"));
        }
        let text = req.read1::<&str>().map_err(|_| invalid())?;
        if !a22x_telephony::gsm::ussd_valid(text) {
            return Err(error("InvalidFormat"));
        }
        if initiate {
            recognize(text, !self.calls.children(key).is_empty())?;
        }
        let operation = if initiate {
            "ussd-start"
        } else {
            "ussd-respond"
        };
        let modem = self.check(key, operation, None)?;
        let serial = self.defer_mm(key, &modem, &method, Some(text))?;
        self.ussd.pending = Some(Pending {
            key,
            initiate,
            serial,
            deadline: Instant::now() + Duration::from_secs(31),
            reply: req.method_return(),
            failed: of_error(Error::Rejected).to_message(req),
            terminated: error("Terminated").to_message(req),
            timed_out: of_error(Error::Timeout).to_message(req),
        });
        Ok(())
    }

    pub fn cancel_ussd(&mut self, reply: Message, key: Binding) -> Reply {
        if !self.ussd.pending.as_ref().is_some_and(|p| p.key == key)
            && !matches!(
                self.radios[&key.slot].ussd_state(),
                Some("active" | "user-response")
            )
        {
            return Err(error("NotActive"));
        }
        let modem = self.check(key, "ussd-cancel", None)?;
        self.control_mm(key, &modem, "Cancel")?;
        self.ussd
            .withdraw(self.bus, key)
            .map_err(|_| unavailable())?;
        Ok(reply)
    }

    pub fn ussd_reply(&mut self, message: &Message) -> Result<()> {
        if message.sender().as_deref() != Some(self.peer.owner)
            || !self
                .ussd
                .pending
                .as_ref()
                .is_some_and(|p| Some(p.serial) == message.get_reply_serial())
        {
            return Ok(());
        }
        let pending = self.ussd.pending.take().unwrap();
        if self.check(pending.key, "ussd", None).is_err() {
            return send(self.bus, pending.terminated);
        }
        if Instant::now() >= pending.deadline {
            return send(self.bus, pending.timed_out);
        }
        let Some(text) = gate::string_reply(message) else {
            return send(self.bus, pending.failed);
        };
        let reply = if pending.initiate {
            pending.reply.append2("USSD", Variant(text))
        } else {
            pending.reply.append1(text)
        };
        send(self.bus, reply)
    }

    pub fn ussd_update(&mut self, message: &Message) -> Result<()> {
        let (_, changed, invalidated) = message
            .read3::<String, Props, Vec<String>>()
            .map_err(|_| Fail::Shape)?;
        let Some(radio) = self
            .radios
            .values()
            .find(|r| Some(&*r.view.modem) == message.path().as_deref())
        else {
            return Ok(());
        };
        let key = radio.key;
        if radio.ussd_state().is_none()
            || invalidated.iter().any(|s| s == "State")
            || self.check(key, "ussd", None).is_err()
        {
            return self.refresh();
        }
        let local = self.ussd.pending.as_ref().is_some_and(|p| p.key == key)
            || radio.ussd_state() == Some("active");
        let path = radio.path();
        let radio = self.radios.get_mut(&key.slot).ok_or(Fail::Shape)?;
        if let Some(code) = changed.get("State") {
            let numeric = code
                .0
                .as_any()
                .downcast_ref::<u32>()
                .copied()
                .ok_or(Fail::Shape)?;
            let Some(name) = state(u64::from(numeric))? else {
                return self.refresh();
            };
            if radio.ussd_state() != Some(name) {
                let field = Field::Text(name.to_owned());
                send(
                    self.bus,
                    signal(&path, OF_USSD, "PropertyChanged").append2("State", field.variant()),
                )?;
                radio
                    .view
                    .properties
                    .get_mut(OF_USSD)
                    .ok_or(Fail::Shape)?
                    .insert("State", field);
            }
        }
        if !local {
            let (property, event) = match radio.ussd_state() {
                Some("idle") => ("NetworkNotification", "NotificationReceived"),
                Some("user-response") => ("NetworkRequest", "RequestReceived"),
                _ => return Ok(()),
            };
            if let Some(item) = changed.get(property) {
                if item.0.arg_type() != ArgType::String {
                    return Err(Fail::Shape);
                }
                let text = item.0.as_str().ok_or(Fail::Shape)?;
                if !text.is_empty() {
                    send(self.bus, signal(&path, OF_USSD, event).append1(text))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_codes() {
        assert!(recognize("*123#", false).is_ok());
        assert!(recognize("10", false).is_err());
        assert!(recognize("10", true).is_ok());
        assert!(recognize("*#06#", false).is_err());
        assert!(recognize("123", false).is_err());
    }
}
