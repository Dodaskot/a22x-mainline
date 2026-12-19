//! Serialized entry points with one outstanding submission and delayed reply.
use super::{
    bus::*,
    mm_properties::{property, simple_status},
    schema,
    view::{of_modem_props, Node},
    Adapter, Pending,
};
use a22x_telephony::{
    backend::{Action, CallState, Id, Outcome, SmsOptions, Start, State, Ticket},
    subscription::{Binding, Selection, Service},
    Error,
};
use dbus::{arg::ArgType, Message, MethodErr};
use std::time::Duration;

fn sms_text(params: &Props) -> Result<String, Error> {
    // libmm-glib normalizes a zero-length byte array to absent. Some Qt
    // clients include that array in every text-only Create dictionary.
    if let Some(data) = params.get("data") {
        if &*data.0.signature() != "ay" {
            return Err(Error::InvalidArgs);
        }
        let bytes = data.0.as_iter().ok_or(Error::InvalidArgs)?;
        if bytes.count() != 0 {
            return Err(if params.contains_key("text") {
                Error::InvalidArgs
            } else {
                Error::Unsupported
            });
        }
    }
    field(params, "text")
}

fn sms_options(params: &Props) -> Result<SmsOptions, Error> {
    let report = match params.get("delivery-report-request") {
        Some(v) => {
            *v.0.as_any()
                .downcast_ref::<bool>()
                .ok_or(Error::InvalidArgs)?
        }
        None => false,
    };
    let minutes = if let Some(validity) = params.get("validity") {
        if &*validity.0.signature() != "(uv)" {
            return Err(Error::InvalidArgs);
        }
        let mut fields = validity.0.as_iter().ok_or(Error::InvalidArgs)?;
        let kind = fields
            .next()
            .and_then(|v| v.as_u64())
            .ok_or(Error::InvalidArgs)?;
        if kind > 1 {
            return Err(Error::Unsupported);
        }
        let mut data = fields
            .next()
            .and_then(|v| v.as_iter())
            .ok_or(Error::InvalidArgs)?;
        let inner = data.next().ok_or(Error::InvalidArgs)?;
        if inner.arg_type() != ArgType::UInt32 {
            return Err(Error::InvalidArgs);
        }
        let duration = u32::try_from(inner.as_u64().ok_or(Error::InvalidArgs)?)
            .map_err(|_| Error::InvalidArgs)?;
        match (kind, duration) {
            (0, 0) => None,
            (1, minutes) => Some(minutes),
            _ => return Err(Error::InvalidArgs),
        }
    } else {
        None
    };
    SmsOptions::new(minutes, report)
}

fn field(params: &Props, key: &str) -> Result<String, Error> {
    let v = params.get(key).ok_or(Error::InvalidArgs)?;
    if v.0.arg_type() != ArgType::String {
        return Err(Error::InvalidArgs);
    }
    Ok(v.0.as_str().ok_or(Error::InvalidArgs)?.to_owned())
}

impl Adapter {
    pub(super) fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    pub fn wait(&self) -> Duration {
        self.pending.as_ref().map_or(Duration::from_secs(60), |p| {
            Duration::from_nanos(p.ticket.deadline().saturating_sub(self.now()))
                .max(Duration::from_millis(1))
        })
    }

    pub fn expire(&mut self) -> Vec<Message> {
        let Some(p) = self.pending.as_ref() else {
            return Vec::new();
        };
        if self.now() < p.ticket.deadline() {
            return Vec::new();
        }
        if p.events {
            let ticket = p.ticket;
            if let Err(error) = self.expire_status() {
                self.respond(ticket, Err(error));
            }
        } else {
            let _ = self.complete(p.ticket, Outcome::Unknown);
        }
        self.notifications()
    }

    fn notifications(&mut self) -> Vec<Message> {
        let mut results = self.publish();
        results.extend(self.completion.take());
        results
    }

    pub(super) fn respond(&mut self, ticket: Ticket, outcome: Result<(), Error>) {
        if self.pending.as_ref().is_some_and(|p| p.ticket == ticket) {
            if let Some(request) = self.pending.take().and_then(|p| p.request) {
                self.completion = Some(match outcome {
                    Ok(()) => request.method_return(),
                    Err(error) => failure(SMS, error).to_message(&request),
                });
            }
        }
    }

    pub fn handle(&mut self, request: Message) -> Vec<Message> {
        // Test-only method attempt counters include refused calls to an
        // already removed object. No paths or request data are recorded.
        let counter = match (request.interface().as_deref(), request.member().as_deref()) {
            (Some(MESSAGING), Some("Create")) => Some(&mut self.sms_counts[0]),
            (Some(SMS), Some("Send")) => Some(&mut self.sms_counts[1]),
            (Some(MESSAGING), Some("Delete")) => Some(&mut self.sms_counts[2]),
            (Some(VOICE), Some("CreateCall")) => Some(&mut self.voice_counts[0]),
            (Some(CALL), Some("Start")) => Some(&mut self.voice_counts[1]),
            (Some(VOICE), Some("DeleteCall")) => Some(&mut self.voice_counts[2]),
            _ => None,
        };
        if let Some(count) = counter {
            *count = count.saturating_add(1);
        }
        let defaults = self.engine.preferences();
        let may_defer = self.pending.is_none()
            && request.interface().as_deref() == Some(SMS)
            && request.member().as_deref() == Some("Send");
        let routed = self.route(&request);
        if let Some(p) = self.pending.as_ref() {
            let owner = p.ticket.owner();
            if self.engine.line(owner.slot).owner != owner {
                // A late receipt can only release the old transaction fence.
                self.respond(p.ticket, Err(Error::Stale));
            }
        }
        let mut results = self.notifications();
        if defaults != self.engine.preferences() {
            let mut props = self.telephony();
            props.retain(|name, _| name == "Defaults");
            results.push(signal(ROOT, PROPS, "PropertiesChanged").append3(
                TELEPHONY,
                props,
                Vec::<String>::new(),
            ));
        }
        if !request.get_no_reply() {
            if may_defer && routed.is_ok() {
                if let Some(pending) = self.pending.as_mut() {
                    pending.request = Some(request);
                    return results;
                }
            }
            results.push(routed.unwrap_or_else(|e| e.to_message(&request)));
        }
        results
    }

    fn route(&mut self, req: &Message) -> Reply {
        let path = req.path().ok_or_else(invalid)?;
        let iface = req.interface().ok_or_else(invalid)?;
        let method = req.member().ok_or_else(invalid)?;
        let (iface, method) = (&*iface, &*method);
        let node = self.node(&path).ok_or_else(|| MethodErr::no_path(&path))?;
        let mut fields = self.interfaces(node);
        if !fields.contains_key(iface) {
            return Err(MethodErr::no_interface(iface));
        }
        schema::validate(req, iface, method)?;
        let ret = req.method_return();
        let err = |e| failure(iface, e);
        let id = match node {
            Node::Mm(id) | Node::Of(id) => Some(id),
            _ => None,
        };
        match (iface, method) {
            (INTROSPECT, _) => return Ok(ret.append1(schema::xml(&fields, &self.children(&path)))),
            (PROPS, _) => return property(req, method, fields),
            (PEER, "Ping") => return Ok(ret),
            (OM, "GetManagedObjects") => {
                let objects: Managed = self
                    .lines()
                    .map(|line| (modem(line.owner.slot), self.modem_interfaces(line)))
                    .collect();
                return Ok(ret.append1(objects));
            }
            (MANAGER, "GetModems") => {
                let objects: Vec<_> = self
                    .lines()
                    .map(|line| (of_modem(line.owner.slot), of_modem_props(line)))
                    .collect();
                return Ok(ret.append1(objects));
            }
            (TELEPHONY, "SetDefault") => return self.set_default(req),
            (REPLAY, _) => return self.control(req, method),
            (_, "GetProperties") if iface.starts_with("org.ofono.") => {
                return Ok(ret.append1(fields.remove(iface).ok_or_else(invalid)?))
            }
            (CALL, "Start")
            | (CALL, "Accept")
            | (CALL | OF_CALL, "Hangup")
            | (OF_CALL, "Answer")
            | (SMS, "Send") => {
                let action = match method {
                    "Start" => Action::Start,
                    "Accept" | "Answer" => Action::Answer,
                    "Hangup" => Action::Hangup,
                    _ => Action::Send,
                };
                self.submit(id.ok_or_else(invalid)?, action, false)
                    .map_err(err)?;
                return Ok(ret);
            }
            (OF_SMS, "Cancel") => {
                return Err((
                    "org.ofono.Error.AccessDenied",
                    "submission already in progress",
                )
                    .into())
            }
            _ => {}
        }
        let slot = match node {
            Node::Modem(slot) | Node::Radio(slot) => slot,
            _ => return Err(err(Error::Unsupported)),
        };
        let owner = self.engine.line(slot).owner;
        match (iface, method) {
            (SIMPLE, "GetStatus") => Ok(ret.append1(simple_status(fields).map_err(err)?)),
            (MODEM, "ListBearers") => Ok(ret.append1(Vec::<ObjectPath>::new())),
            (VOICE, "ListCalls") => Ok(ret.append1(self.paths(slot, Service::Voice))),
            (MESSAGING, "List") => Ok(ret.append1(self.paths(slot, Service::Messaging))),
            (OF_VOICE, "GetCalls") => Ok(ret.append1(self.of_list(slot, Service::Voice))),
            (OF_MSG, "SetProperty") => {
                let (name, requested) = req.read2::<String, Value>().map_err(|_| invalid())?;
                if name != "UseDeliveryReports" {
                    return Err(err(Error::Unsupported));
                }
                let enabled = requested
                    .0
                    .as_any()
                    .downcast_ref::<bool>()
                    .ok_or_else(|| err(Error::InvalidArgs))?;
                // This profile never requests delivery reports. Setting the
                // current value is idempotent, enabling it is unsupported.
                if *enabled {
                    return Err(err(Error::Unsupported));
                }
                Ok(ret)
            }
            (OF_MSG, "GetMessages") => Ok(ret.append1(self.of_list(slot, Service::Messaging))),
            (VOICE, "CreateCall") | (MESSAGING, "Create") => {
                let params = req.read1::<Props>().map_err(|_| invalid())?;
                let number = field(&params, "number").map_err(err)?;
                if params.keys().any(|k| {
                    k != "number"
                        && (iface != MESSAGING
                            || !matches!(
                                k.as_str(),
                                "text" | "data" | "validity" | "delivery-report-request"
                            ))
                }) {
                    return Err(err(Error::Unsupported));
                }
                let id = if iface == VOICE {
                    self.engine.create_call(Selection::Explicit(slot), number)
                } else {
                    self.engine.create_sms_with(
                        Selection::Explicit(slot),
                        number,
                        sms_text(&params).map_err(err)?,
                        sms_options(&params).map_err(err)?,
                    )
                }
                .map_err(err)?;
                Ok(ret.append1(mm_object(id, self.engine.object(id).map_err(err)?.state)))
            }
            (VOICE, "DeleteCall") | (MESSAGING, "Delete") => {
                let target = req.read1::<ObjectPath>().map_err(|_| invalid())?;
                let Some(Node::Mm(id)) = self.node(&target) else {
                    return Err(err(Error::NotFound));
                };
                let object = self.engine.object(id).map_err(err)?;
                if object.owner != owner
                    || (object.state.service() == Service::Voice) != (iface == VOICE)
                {
                    return Err(err(Error::InvalidArgs));
                }
                if matches!(object.state,State::Call(state,_) if !matches!(state,CallState::Draft|CallState::Ended))
                {
                    self.submit(id, Action::Hangup, false).map_err(err)?;
                }
                self.engine.delete(owner, id).map_err(err)?;
                Ok(ret)
            }
            (VOICE | OF_VOICE, "HangupAll") => {
                let active = self.engine.objects().find(|o| o.owner == owner &&
                    matches!(o.state,State::Call(s,_) if !matches!(s,CallState::Draft|CallState::Ended))).map(|o|o.id);
                if let Some(id) = active {
                    self.submit(id, Action::Hangup, false).map_err(err)?;
                }
                Ok(ret)
            }
            (OF_VOICE, "Dial") | (OF_MSG, "SendMessage") => {
                let (number, param) = req.read2::<String, String>().map_err(|_| invalid())?;
                let voice = iface == OF_VOICE;
                if voice && !matches!(param.as_str(), "" | "default") {
                    return Err(err(if matches!(param.as_str(), "enabled" | "disabled") {
                        Error::Unsupported
                    } else {
                        Error::InvalidArgs
                    }));
                }
                let action = if voice { Action::Start } else { Action::Send };
                if self.engine.unresolved().is_some() {
                    return Err(err(Error::InProgress));
                }
                self.match_script(owner, action, !voice).map_err(err)?;
                let id = if voice {
                    self.engine.create_call(Selection::Explicit(slot), number)
                } else {
                    self.engine
                        .create_sms(Selection::Explicit(slot), number, param)
                }
                .map_err(|e| {
                    if e == Error::InvalidArgs {
                        (
                            "org.ofono.Error.InvalidFormat",
                            "invalid recipient or payload",
                        )
                            .into()
                    } else {
                        err(e)
                    }
                })?;
                let state = self.engine.object(id).map_err(err)?.state;
                if let Err(e) = self.submit(id, action, !voice) {
                    // A refused local request must not leave a sendable orphan.
                    // Keep a network failure or unknown transaction for auditing.
                    if self.engine.unresolved().is_none()
                        && self.engine.object(id).map_err(err)?.state == state
                    {
                        self.engine.delete(owner, id).map_err(err)?;
                    }
                    return Err(err(e));
                }
                Ok(ret.append1(of_object(slot, id, state)))
            }
            _ => Err(err(Error::Unsupported)),
        }
    }

    fn match_script(&self, owner: Binding, action: Action, queue_reply: bool) -> Result<(), Error> {
        self.journal.ready()?;
        let script = self.script.as_ref().ok_or(Error::Unsupported)?;
        if script.owner != owner || script.action != action {
            return Err(Error::Protocol);
        }
        if queue_reply && script.outcome.is_some() {
            return Err(Error::InvalidArgs);
        }
        Ok(())
    }

    /// The test harness provides exactly one expected action, binding and
    /// result. No scripted delivery means no success and no submission.
    fn submit(&mut self, id: Id, action: Action, queue_reply: bool) -> Result<(), Error> {
        if !self.engine.needs_submission(id, action)? {
            return Ok(());
        }
        let owner = self.engine.object(id)?.owner;
        if let Err(error) = self.match_script(owner, action, queue_reply) {
            if action == Action::Start && error == Error::Unsupported {
                self.engine.refuse_draft(owner, id)?;
            }
            return Err(error);
        }
        let Start::Submit(ticket) = self.engine.begin(id, action, self.now())? else {
            return Ok(());
        };
        if let Err(e) = self.journal.prepare(ticket) {
            // No script has run. Close the in-memory operation while the
            // journal blocks any further requests after an I/O failure.
            let _ = self.engine.finish(ticket, Outcome::Rejected, self.now());
            self.script = None;
            return Err(e);
        }
        let script = self.script.take().ok_or(Error::Protocol)?;
        if script.events {
            self.begin_status(ticket)?;
            self.pending = Some(Pending {
                ticket,
                events: true,
                request: None,
            });
            return Ok(());
        }
        if action == Action::Send {
            if let Err(e) = self.claim_sms_part(ticket) {
                let _ = self.engine.finish(ticket, Outcome::Rejected, self.now());
                if self.engine.unresolved().is_none() {
                    self.journal.settle(ticket.into())?;
                }
                return Err(e);
            }
        }
        self.submissions += 1;
        if let Some(outcome) = script.outcome {
            // An explicit immediate fixture outcome covers every scripted
            // part. A deferred script needs a separate numbered proof for
            // each part and stays pending until the final confirmation.
            loop {
                self.complete(ticket, outcome)?;
                if self.engine.unresolved() != Some(ticket) {
                    break;
                }
            }
        } else {
            self.pending = Some(Pending {
                ticket,
                events: false,
                request: None,
            });
        }
        Ok(())
    }

    fn claim_sms_part(&mut self, ticket: Ticket) -> Result<(), Error> {
        let part = self.engine.take_sms_part(ticket, self.now())?;
        if part.bytes.is_empty() {
            return Err(Error::Protocol);
        }
        self.sms_parts = self.sms_parts.saturating_add(1);
        Ok(())
    }

    pub(super) fn complete(&mut self, ticket: Ticket, outcome: Outcome) -> Result<(), Error> {
        let result = self.settle(ticket, outcome);
        if result == Ok(false) {
            return Ok(());
        }
        let result = result.map(|_| ());
        self.respond(ticket, result);
        result
    }

    fn settle(&mut self, ticket: Ticket, outcome: Outcome) -> Result<bool, Error> {
        if self.journal.outstanding() != Some(ticket.into()) {
            return Err(Error::Protocol);
        }
        let result = if let Some((number, _)) = self.engine.sms_progress(ticket) {
            match self
                .engine
                .finish_sms_part(ticket, number, outcome, self.now())
            {
                Ok(false) => {
                    match self.claim_sms_part(ticket) {
                        Ok(()) => return Ok(false),
                        // No subsequent dispatch occurred. Close this failed
                        // message, never leave a sendable remainder.
                        Err(_) => self.engine.finish(ticket, Outcome::Rejected, self.now()),
                    }
                }
                Ok(true) => Ok(()),
                Err(Error::Stale) => self.engine.reconcile_sms_part(ticket, number, outcome),
                Err(error) => Err(error),
            }
        } else {
            match self.engine.finish(ticket, outcome, self.now()) {
                Err(Error::Stale) => self.engine.reconcile(ticket, outcome),
                other => other,
            }
        };
        // A proven result on a removed generation releases the fence.
        // It still cannot acknowledge anything on the replacement SIM.
        if self.engine.unresolved().is_none() {
            self.journal.settle(ticket.into())?;
        }
        result.map(|()| true)
    }
}
