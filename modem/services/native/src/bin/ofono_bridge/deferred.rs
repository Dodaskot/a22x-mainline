//! MM Create and Cancel are independent asynchronous calls. A serial is
//! consumed once, even on a malformed result or failed postcondition. The
//! original SMS body and USSD arguments are never stored in this queue.
use super::*;

#[cfg(test)]
#[path = "deferred_tests.rs"]
mod tests;

type Answer<T> = std::result::Result<T, MethodErr>;

pub(super) fn handles(message: &Message) -> bool {
    matches!(
        (message.interface().as_deref(), message.member().as_deref()),
        (Some(OF_MSG), Some("SendMessage"))
            | (Some(OF_USSD), Some("Cancel"))
            | (
                Some(OF_SIM),
                Some("EnterPin" | "ResetPin" | "ChangePin" | "LockPin" | "UnlockPin")
            )
    )
}

pub(super) struct Ticket {
    pub(super) key: Binding,
    pub(super) modem: ObjectPath,
    pub(super) radio: ObjectPath,
    serial: u32,
    pub(super) deadline: Instant,
    success: Message,
    errors: Vec<(&'static str, Message)>,
    failed: Message,
}

impl Ticket {
    pub(super) fn new(req: &Message, key: Binding, modem: ObjectPath, serial: u32) -> Self {
        let errors = [
            Error::WrongState,
            Error::Timeout,
            Error::InvalidArgs,
            Error::InProgress,
            Error::Unsupported,
        ]
        .into_iter()
        .map(|e| (e.ofono(), of_error(e).to_message(req)))
        .collect();
        Self {
            key,
            modem,
            radio: req.path().unwrap().into_static(),
            serial,
            deadline: Instant::now() + action_limit(),
            success: req.method_return(),
            errors,
            failed: of_error(Error::Rejected).to_message(req),
        }
    }

    pub(super) fn start_sent(&mut self, serial: u32, sent: Instant) {
        self.serial = serial;
        self.deadline = sent + action_limit();
    }

    pub(super) fn caller(&self) -> Option<String> {
        self.success
            .destination()
            .filter(|name| name.starts_with(':'))
            .map(|name| name.to_string())
    }

    pub(super) fn matches(&self, owner: &str, message: &Message) -> bool {
        matches!(
            message.msg_type(),
            MessageType::MethodReturn | MessageType::Error
        ) && message.sender().as_deref() == Some(owner)
            && message.get_reply_serial() == Some(self.serial)
    }

    pub(super) fn validate(&self, current: bool, message: &Message, now: Instant) -> Answer<()> {
        if !current {
            return Err(unavailable());
        }
        if now >= self.deadline {
            return Err(of_error(Error::Timeout));
        }
        if let Some(error) = remote_error(message) {
            return Err(match error.name() {
                Some("org.freedesktop.DBus.Error.NoReply") => of_error(Error::Timeout),
                Some("org.freedesktop.DBus.Error.UnknownMethod") => of_error(Error::Unsupported),
                Some("org.freedesktop.DBus.Error.InvalidArgs") => of_error(Error::InvalidArgs),
                _ => remote(error),
            });
        }
        if message.msg_type() != MessageType::MethodReturn {
            return Err(of_error(Error::Rejected));
        }
        Ok(())
    }

    pub(super) fn answer(self, result: Answer<Option<ObjectPath>>) -> Message {
        match result {
            Ok(Some(path)) => self.success.append1(path),
            Ok(None) => self.success,
            Err(error) => {
                let name = error.errorname().strip_prefix("org.ofono.Error.");
                self.errors
                    .into_iter()
                    .find(|(k, _)| Some(*k) == name)
                    .map(|(_, m)| m)
                    .unwrap_or(self.failed)
            }
        }
    }

    fn cancellation(
        &self,
        current: bool,
        message: &Message,
        idle: impl FnOnce() -> bool,
    ) -> Answer<Option<ObjectPath>> {
        self.validate(current, message, Instant::now())?;
        if !gate::empty_reply(message) || !idle() {
            return Err(unavailable());
        }
        if Instant::now() >= self.deadline {
            return Err(of_error(Error::Timeout));
        }
        Ok(None)
    }
}

struct Held {
    failed: Message,
    terminated: Message,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Queue {
    create: Option<(Ticket, Vec<ObjectPath>)>,
    cancel: Option<Ticket>,
    held: Option<Held>,
    /// One code at a time. The line gets a new generation when its card is
    /// unlocked, so this waits for MM's answer and not for the old line.
    sim: Option<Ticket>,
}

impl Queue {
    pub(super) fn quiet(&self) -> bool {
        self.create.is_none() && self.cancel.is_none() && self.held.is_none() && self.sim.is_none()
    }

    pub(super) fn busy_create(&self) -> bool {
        self.create.is_some()
    }
    pub(super) fn busy_cancel(&self) -> bool {
        self.cancel.is_some()
    }
    pub(super) fn cancel_for(&self, key: Binding) -> bool {
        self.cancel.as_ref().is_some_and(|t| t.key == key)
    }
    pub(super) fn hold_cancel_failure(
        &mut self,
        failed: Message,
        terminated: Message,
        deadline: Instant,
    ) -> Result<()> {
        if self.held.is_some() || self.cancel.is_none() {
            return Err(Fail::Shape);
        }
        self.held = Some(Held {
            failed,
            terminated,
            deadline,
        });
        Ok(())
    }

    fn original(&mut self, terminated: bool) -> Option<Message> {
        self.held
            .take()
            .map(|h| if terminated { h.terminated } else { h.failed })
    }

    // The original Initiate/Respond and the Cancel have separate callers
    // and serials. Only a confirmed cancellation or loss of the binding
    // terminates the original session. A refusal keeps its own MM error.
    fn resolve_cancel(
        &mut self,
        current: bool,
        result: &Answer<Option<ObjectPath>>,
    ) -> (Option<Message>, bool) {
        let terminate = !current || result.is_ok();
        (self.original(terminate), terminate)
    }

    pub(super) fn wait(&self, now: Instant) -> Duration {
        [
            self.create.as_ref().map(|(t, _)| t.deadline),
            self.cancel.as_ref().map(|t| t.deadline),
            self.held.as_ref().map(|h| h.deadline),
            self.sim.as_ref().map(|t| t.deadline),
        ]
        .into_iter()
        .flatten()
        .min()
        .map_or(Duration::from_secs(60), |deadline| {
            deadline.saturating_duration_since(now)
        })
    }

    fn take_expired(&mut self, now: Instant) -> Vec<Message> {
        let mut out = Vec::new();
        if self.create.as_ref().is_some_and(|(t, _)| now >= t.deadline) {
            let (ticket, _) = self.create.take().unwrap();
            out.push(ticket.answer(Err(of_error(Error::Timeout))));
        }
        if let Some(ticket) = self.sim.take_if(|t| now >= t.deadline) {
            out.push(ticket.answer(Err(of_error(Error::Timeout))));
        }
        let timed_out = self.cancel.as_ref().is_some_and(|t| now >= t.deadline);
        if timed_out || self.held.as_ref().is_some_and(|h| now >= h.deadline) {
            out.extend(self.original(false));
        }
        if timed_out {
            out.push(
                self.cancel
                    .take()
                    .unwrap()
                    .answer(Err(of_error(Error::Timeout))),
            );
        }
        out
    }

    pub(super) fn expire(&mut self, bus: &Endpoint, now: Instant) -> Result<()> {
        for reply in self.take_expired(now) {
            send(bus, reply)?;
        }
        Ok(())
    }

    fn stale_create(&mut self, key: Binding) -> Option<Message> {
        if self.create.as_ref()?.0.key != key {
            return None;
        }
        self.create
            .take()
            .map(|(ticket, _)| ticket.answer(Err(unavailable())))
    }

    pub(super) fn withdraw_create(&mut self, bus: &Endpoint, key: Binding) -> Result<()> {
        if let Some(reply) = self.stale_create(key) {
            send(bus, reply)?;
        }
        Ok(())
    }

    pub(super) fn withdraw_cancel(&mut self, bus: &Endpoint, key: Binding) -> Result<()> {
        if self.cancel_for(key) {
            if let Some(reply) = self.original(true) {
                send(bus, reply)?;
            }
            send(bus, self.cancel.take().unwrap().answer(Err(unavailable())))?;
        }
        Ok(())
    }

    pub(super) fn lost(&mut self, bus: &Endpoint) -> Result<()> {
        if let Some((ticket, _)) = &self.create {
            self.withdraw_create(bus, ticket.key)?;
        }
        if let Some(ticket) = &self.cancel {
            self.withdraw_cancel(bus, ticket.key)?;
        }
        if let Some(ticket) = self.sim.take() {
            send(bus, ticket.answer(Err(unavailable())))?;
        }
        Ok(())
    }

    fn take_create(&mut self, owner: &str, message: &Message) -> Option<(Ticket, Vec<ObjectPath>)> {
        if !self.create.as_ref()?.0.matches(owner, message) {
            return None;
        }
        self.create.take()
    }
    fn take_sim(&mut self, owner: &str, message: &Message) -> Option<Ticket> {
        self.sim.take_if(|t| t.matches(owner, message))
    }
    fn take_cancel(&mut self, owner: &str, message: &Message) -> Option<Ticket> {
        if !self.cancel.as_ref()?.matches(owner, message) {
            return None;
        }
        self.cancel.take()
    }
}

impl Bridge<'_> {
    pub(super) fn start_deferred(&mut self, req: &Message) -> Answer<()> {
        let path = req.path().ok_or_else(invalid)?;
        let iface = req.interface().ok_or_else(invalid)?;
        let method = req.member().ok_or_else(invalid)?;
        let (interfaces, _, binding) = self.discover(&path)?;
        if !interfaces.contains_key(&*iface) {
            return Err(MethodErr::no_interface(&*iface));
        }
        validate_with(req, &iface, &method, methods)?;
        let key = binding.ok_or_else(invalid)?;
        let modem = self.radios[&key.slot].view.modem.clone();
        match (&*iface, &*method) {
            (OF_MSG, "SendMessage") => {
                let (before, serial) = self.begin_create(req, key, &modem)?;
                self.deferred.create = Some((Ticket::new(req, key, modem, serial), before));
            }
            (OF_USSD, "Cancel") => {
                let serial = self.begin_cancel(key, &modem)?;
                self.deferred.cancel = Some(Ticket::new(req, key, modem, serial));
            }
            (OF_SIM, _) => {
                if self.deferred.sim.is_some() {
                    return Err(of_error(Error::InProgress));
                }
                let call = sim::forward(
                    req,
                    &method,
                    &self.radios[&key.slot].view.sim,
                    self.peer.owner,
                )?;
                let serial = self.bus.send(call).map_err(|()| unavailable())?;
                self.deferred.sim = Some(Ticket::new(req, key, modem, serial));
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }

    pub(super) fn current_ticket(&self, ticket: &Ticket, op: &str) -> bool {
        self.radios
            .get(&ticket.key.slot)
            .is_some_and(|r| r.path() == ticket.radio)
            && self.check(ticket.key, op, None).as_ref().ok() == Some(&ticket.modem)
    }

    pub(super) fn deferred_reply(&mut self, message: &Message) -> Result<bool> {
        if let Some((ticket, before)) = self.deferred.take_create(self.peer.owner, message) {
            let answer = sms::create::submit_created(self, ticket, &before, message);
            send(self.bus, answer)?;
        } else if let Some(ticket) = self.deferred.take_cancel(self.peer.owner, message) {
            let current = self.current_ticket(&ticket, "ussd");
            let result = ticket.cancellation(current, message, || {
                self.cancel_idle(ticket.key, &ticket.modem)
            });
            let (original, terminate) = self.deferred.resolve_cancel(current, &result);
            if let Some(reply) = original {
                send(self.bus, reply)?;
            }
            if terminate {
                self.ussd.withdraw(self.bus, ticket.key)?;
            }
            send(self.bus, ticket.answer(result))?;
        } else if let Some(ticket) = self.deferred.take_sim(self.peer.owner, message) {
            let result = ticket
                .validate(true, message, Instant::now())
                .and_then(|()| {
                    gate::empty_reply(message)
                        .then_some(None)
                        .ok_or_else(unavailable)
                });
            send(self.bus, ticket.answer(result))?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
