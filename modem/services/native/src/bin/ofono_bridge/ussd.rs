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
    unsupported: Message,
    busy: Message,
    invalid: Message,
    terminated: Message,
    timed_out: Message,
}

impl Pending {
    fn new(req: &Message, key: Binding, serial: u32, initiate: bool, sent: Instant) -> Self {
        // D18 uses LONG for both Initiate and Respond. Preserve only
        // addressed reply headers, never the command or the user's reply.
        Self {
            key,
            initiate,
            serial,
            deadline: sent + action_limit(),
            reply: req.method_return(),
            failed: of_error(Error::Rejected).to_message(req),
            unsupported: of_error(Error::Unsupported).to_message(req),
            busy: of_error(Error::InProgress).to_message(req),
            invalid: of_error(Error::InvalidArgs).to_message(req),
            terminated: error("Terminated").to_message(req),
            timed_out: of_error(Error::Timeout).to_message(req),
        }
    }

    fn complete(self, message: &Message, current: bool, now: Instant) -> Message {
        if !current {
            return self.terminated;
        }
        if now >= self.deadline {
            return self.timed_out;
        }
        if let Some(remote) = remote_error(message) {
            // Map the owner's error name only. The diagnostic body can
            // contain arbitrary text and must not reach another client.
            return match remote.name() {
                Some("org.freedesktop.DBus.Error.NoReply") => self.timed_out,
                Some(
                    "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.ModemManager1.Error.Core.Unsupported",
                ) => self.unsupported,
                Some("org.freedesktop.ModemManager1.Error.Core.InProgress") => self.busy,
                Some(
                    "org.freedesktop.DBus.Error.InvalidArgs"
                    | "org.freedesktop.ModemManager1.Error.Core.InvalidArgs",
                ) => self.invalid,
                _ => self.failed,
            };
        }
        let Some(text) = gate::string_reply(message) else {
            return self.failed;
        };
        if self.initiate {
            self.reply.append2("USSD", Variant(text))
        } else {
            self.reply.append1(text)
        }
    }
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
    pub(super) fn quiet(&self) -> bool {
        self.pending.is_none()
    }

    pub fn wait(&self) -> Duration {
        self.wait_at(Instant::now())
    }
    fn wait_at(&self, now: Instant) -> Duration {
        self.pending.as_ref().map_or(Duration::from_secs(60), |p| {
            p.deadline
                .saturating_duration_since(now)
                .max(Duration::from_millis(1))
        })
    }
    fn take_expired(&mut self, now: Instant) -> Option<Message> {
        if now < self.pending.as_ref()?.deadline {
            return None;
        }
        self.pending.take().map(|p| p.timed_out)
    }
    pub fn expire(&mut self, bus: &Endpoint) -> Result<()> {
        if let Some(message) = self.take_expired(Instant::now()) {
            send(bus, message)?;
        }
        Ok(())
    }
    fn take_reply(&mut self, owner: &str, message: &Message) -> Option<Pending> {
        if message.sender().as_deref() != Some(owner)
            || message.get_reply_serial() != Some(self.pending.as_ref()?.serial)
        {
            return None;
        }
        self.pending.take()
    }

    fn allow_response(
        &self,
        key: Binding,
        state: Option<&str>,
    ) -> std::result::Result<(), MethodErr> {
        // PropertiesChanged(idle) may precede the reply on the same line.
        // Its caller is still waiting. An idle, unrelated line has no menu.
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.key == key || state != Some("idle"))
        {
            return Err(of_error(Error::InProgress));
        }
        if state != Some("user-response") {
            return Err(error("NotActive"));
        }
        Ok(())
    }

    fn take_withdrawn(&mut self, key: Binding) -> Option<Message> {
        if self.pending.as_ref()?.key != key {
            return None;
        }
        self.pending.take().map(|p| p.terminated)
    }

    pub fn withdraw(&mut self, bus: &Endpoint, key: Binding) -> Result<()> {
        if let Some(message) = self.take_withdrawn(key) {
            send(bus, message)?;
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
        if self.deferred.busy_cancel() {
            return Err(of_error(Error::InProgress));
        }
        let initiate = &*method == "Initiate";
        let text = req.read1::<&str>().map_err(|_| invalid())?;
        if initiate {
            if text.is_empty() {
                return Err(error("InvalidFormat"));
            }
            if self.ussd.pending.is_some()
                || self
                    .radios
                    .values()
                    .any(|r| matches!(r.ussd_state(), Some("active" | "user-response")))
            {
                return Err(of_error(Error::InProgress));
            }
        } else {
            self.ussd
                .allow_response(key, self.radios[&key.slot].ussd_state())?;
        }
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
        self.ussd.pending = Some(Pending::new(req, key, serial, initiate, Instant::now()));
        Ok(())
    }

    pub(super) fn begin_cancel(
        &self,
        key: Binding,
        modem: &ObjectPath,
    ) -> std::result::Result<u32, MethodErr> {
        if self.deferred.busy_cancel() {
            return Err(of_error(Error::InProgress));
        }
        if !self.ussd.pending.as_ref().is_some_and(|p| p.key == key)
            && !matches!(
                self.radios[&key.slot].ussd_state(),
                Some("active" | "user-response")
            )
        {
            return Err(error("NotActive"));
        }
        if self.check(key, "ussd-cancel", None)? != *modem {
            return Err(unavailable());
        }
        self.defer_mm(key, modem, "Cancel", None)
    }

    pub(super) fn cancel_idle(&self, key: Binding, modem: &ObjectPath) -> bool {
        let proxy = pinned::proxy(self.bus, self.peer.owner, modem);
        let state: std::result::Result<(Variant<u32>,), _> =
            proxy.method_call(PROPS, "Get", (USSD, "State"));
        // The passive start precondition requires USSD_BOUND to be clear
        // across the shared radio. It never issues another command.
        matches!(state, Ok((Variant(1),)))
            && self.check(key, "ussd-start", None).as_ref().ok() == Some(modem)
    }

    pub fn ussd_reply(&mut self, message: &Message) -> Result<()> {
        let Some(pending) = self.ussd.take_reply(self.peer.owner, message) else {
            return Ok(());
        };
        let current = self.check(pending.key, "ussd", None).is_ok();
        if current
            && message.msg_type() == MessageType::Error
            && self.deferred.cancel_for(pending.key)
        {
            // D18 ends the original request before returning from Cancel.
            // Delay that error only until the cancellation is confirmed.
            let terminated = pending.terminated.duplicate().map_err(|_| Fail::Send)?;
            let deadline = pending.deadline;
            let error = pending.complete(message, true, Instant::now());
            return self
                .deferred
                .hold_cancel_failure(error, terminated, deadline);
        }
        send(self.bus, pending.complete(message, current, Instant::now()))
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
#[path = "ussd_deadlines.rs"]
mod deadlines;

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
