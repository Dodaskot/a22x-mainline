//! oFono admits one pending submission. Each completed child lives until idle.
//! A successful Create is not a successful Send. No object is re-submitted.
use super::*;
use dbus::arg::{ArgType, Variant};
use std::collections::VecDeque;

#[path = "deferred_create.rs"]
pub(super) mod create;
#[path = "sms_receipt.rs"]
mod receipt;
#[path = "sms_submission.rs"]
mod submission;
use submission::Completion;

const MAX_RX: usize = 256;

pub struct Pending {
    pub path: ObjectPath,
    draft: ObjectPath,
    key: Binding,
    radio: ObjectPath,
    serial: Option<u32>,
    read: Option<receipt::Read>,
    sending: bool,
    deadline: Instant,
}

#[derive(Debug, Eq, PartialEq)]
enum Acknowledgement {
    Inspect,
    Rejected,
}

impl Pending {
    fn due(&self) -> Instant {
        self.read.as_ref().map_or(self.deadline, |r| r.due)
    }

    fn take_ack(&mut self, owner: &str, message: &Message) -> Option<Acknowledgement> {
        if message.sender().as_deref() != Some(owner)
            || message.get_reply_serial() != Some(self.serial?)
        {
            return None;
        }
        self.serial = None;
        // OfMessage.send: a successful reply can mean queued. NoReply can
        // also arrive after submission. Neither is evidence of SMS_SENT.
        let inspect = message.msg_type() == MessageType::MethodReturn && gate::empty_reply(message)
            || remote_error(message).as_ref().and_then(dbus::Error::name)
                == Some("org.freedesktop.DBus.Error.NoReply");
        // OfMessage.done consumes a late acknowledgement without another
        // Get once State=4 has already been observed for this draft.
        if inspect && self.sending {
            return None;
        }
        Some(if inspect {
            Acknowledgement::Inspect
        } else {
            Acknowledgement::Rejected
        })
    }

    fn observe(&mut self, signalled: Option<u32>, actual: Option<u32>, now: Instant) -> Completion {
        submission::observe(&mut self.sending, signalled, actual, now, self.deadline)
    }
}

// D18 publishes the terminal State before scheduling an idle drop. Keep
// the read-only view, never a serial or anything that could repeat Send.
struct Terminal {
    key: Binding,
    path: ObjectPath,
    draft: ObjectPath,
    radio: ObjectPath,
    state: &'static str,
    turns_left: u8,
}

impl Terminal {
    fn removed(self) -> Message {
        signal(&self.radio, OF_MSG, "MessageRemoved").append1(self.path)
    }
}

// Bound the lifetime even under a continuous stream of higher priority work.
const IDLE_TURNS: u8 = 64;

struct Incoming {
    key: Binding,
    consumed: bool,
}

impl Incoming {
    // D18 sms_try keeps only RECEIVING open. A delivery report or a
    // binary/unsupported record cannot later turn into a second delivery.
    fn take_text(&mut self, state: Option<u64>, pdu: Option<u64>) -> bool {
        if self.consumed || state == Some(2) {
            return false;
        }
        self.consumed = true;
        state == Some(3) && pdu == Some(1)
    }
}

#[derive(Default)]
pub struct Messages {
    pending: Option<Pending>,
    terminal: VecDeque<Terminal>,
    reports: [Option<Binding>; 2],
    incoming: BTreeMap<ObjectPath, Incoming>,
    seen: BTreeMap<ObjectPath, Binding>,
}
fn state_props(state: &str) -> Props {
    Props::from([("State".into(), value(state.to_owned()))])
}
impl Messages {
    pub(super) fn quiet(&self) -> bool {
        self.pending.is_none()
            && self.terminal.is_empty()
            && self.incoming.values().all(|entry| entry.consumed)
    }

    // Reserve room for the eventual terminal child before issuing Create.
    // A submitted message must always be able to publish its real verdict.
    fn can_create(&self) -> bool {
        self.pending.is_none() && self.terminal.len() < usize::from(IDLE_TURNS)
    }

    fn begin_create(
        &self,
        request: &Message,
        key: Binding,
        busy: bool,
        mut current: impl FnMut() -> std::result::Result<bool, MethodErr>,
        list: impl FnOnce() -> std::result::Result<Vec<ObjectPath>, MethodErr>,
        create: impl FnOnce(Props) -> std::result::Result<u32, MethodErr>,
    ) -> std::result::Result<(Vec<ObjectPath>, u32), MethodErr> {
        let (number, text) = request.read2::<String, String>().map_err(|_| invalid())?;
        if !valid_destination(&number) || text.is_empty() {
            // The standalone replay bridge has its own legacy contract.
            if gate::Policy::TEST {
                return Err(of_error(Error::InvalidArgs));
            }
            return Err(("org.ofono.Error.InvalidFormat", "recipient").into());
        }
        if text.chars().count() > 255 * 153 {
            return Err(of_error(Error::InvalidArgs));
        }
        if !self.can_create() || busy {
            return Err(of_error(Error::InProgress));
        }
        if !current()? {
            return Err(unavailable());
        }
        let before = list()?;
        if !current()? {
            return Err(unavailable());
        }
        // D18 omits the option when reports are off. MM defaults to false.
        let mut fields = Props::from([
            ("number".into(), value(number)),
            ("text".into(), value(text)),
        ]);
        if self.reports(key) {
            fields.insert("delivery-report-request".into(), value(true));
        }
        Ok((before, create(fields)?))
    }

    fn take_completed(&mut self, result: Completion) -> Option<(Pending, bool)> {
        if result == Completion::Pending {
            return None;
        }
        self.pending.take().map(|p| (p, result == Completion::Sent))
    }

    fn finish(&mut self, result: Completion) -> Option<Message> {
        let (p, sent) = self.take_completed(result)?;
        let state = if sent { "sent" } else { "failed" };
        let signal =
            signal(&p.path, OF_SMS, "PropertyChanged").append2("State", value(state.to_owned()));
        self.terminal.push_back(Terminal {
            key: p.key,
            path: p.path,
            draft: p.draft,
            radio: p.radio,
            state,
            turns_left: IDLE_TURNS,
        });
        Some(signal)
    }

    fn remove(&mut self, key: Binding) -> Option<Message> {
        let index = self.terminal.iter().position(|m| m.key == key)?;
        self.terminal.remove(index).map(Terminal::removed)
    }

    // Deleted is an object withdrawal. It carries no delivery verdict.
    // Consume a pending serial as part of the drop so a late reply cannot
    // publish a terminal state or remove a successor a second time.
    fn deleted(&mut self, key: Binding, draft: &ObjectPath) -> Option<Message> {
        if self.seen.get(draft) == Some(&key) {
            self.seen.remove(draft);
        }
        if self.incoming.get(draft).is_some_and(|p| p.key == key) {
            self.incoming.remove(draft);
        }
        if self.pending(key).is_some_and(|p| &p.draft == draft) {
            let p = self.pending.take()?;
            return Some(signal(&p.radio, OF_MSG, "MessageRemoved").append1(p.path));
        }
        let index = self
            .terminal
            .iter()
            .position(|m| m.key == key && &m.draft == draft)?;
        self.terminal.remove(index).map(Terminal::removed)
    }

    fn idle(&mut self, bus_idle: bool) -> Option<Message> {
        if !bus_idle {
            // At most one new submission can finish per dispatch turn.
            // Age all children, so newer ones get their own full window.
            let due = self.terminal.front()?.turns_left == 0;
            for done in &mut self.terminal {
                done.turns_left = done.turns_left.saturating_sub(1);
            }
            if !due {
                return None;
            }
        }
        let done = self.terminal.pop_front()?;
        // D18 remembers a retired outgoing draft until MM deletes it or
        // the line goes away. A later Added must not turn it into an RX.
        self.seen.insert(done.draft.clone(), done.key);
        Some(done.removed())
    }

    pub fn remove_idle(&mut self, bus: &Endpoint, bus_idle: bool) -> Result<()> {
        while let Some(removed) = self.idle(bus_idle) {
            send(bus, removed)?;
            if !bus_idle {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn views(&self, key: Binding) -> impl Iterator<Item = (&ObjectPath, &'static str)> {
        self.terminal
            .iter()
            .filter(move |t| t.key == key)
            .map(|t| (&t.path, t.state))
            .chain(self.pending(key).map(|p| (&p.path, "pending")))
    }

    fn properties_at(&self, key: Binding, source: &str) -> Option<Props> {
        self.views(key)
            .find_map(|(path, state)| (**path == *source).then(|| state_props(state)))
    }

    fn listing(&self, key: Binding) -> Vec<(ObjectPath, Props)> {
        self.views(key)
            .map(|(path, state)| (path.clone(), state_props(state)))
            .collect()
    }

    pub fn reports(&self, key: Binding) -> bool {
        self.reports[key.slot.number() as usize - 1] == Some(key)
    }
    pub fn pending(&self, key: Binding) -> Option<&Pending> {
        self.pending.as_ref().filter(|p| p.key == key)
    }
    fn expire_at(&mut self, now: Instant) -> Option<Message> {
        if now < self.pending.as_ref()?.due() {
            return None;
        }
        self.finish(Completion::Failed)
    }

    pub fn wait(&self) -> Duration {
        if !self.terminal.is_empty() {
            return Duration::ZERO;
        }
        self.pending.as_ref().map_or(Duration::from_secs(60), |p| {
            p.due()
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1))
        })
    }
    fn forget_line(&mut self, key: Binding) {
        if self.reports(key) {
            self.reports[key.slot.number() as usize - 1] = None;
        }
        self.incoming.retain(|_, msg| msg.key != key);
        self.seen.retain(|_, owner| *owner != key);
    }

    fn withdraw_line(&mut self, key: Binding) -> Vec<Message> {
        let mut events = Vec::new();
        if self.pending(key).is_some() {
            events.extend(self.finish(Completion::Failed));
        }
        while let Some(removed) = self.remove(key) {
            events.push(removed);
        }
        self.forget_line(key);
        events
    }

    pub(super) fn withdraw(&mut self, prior: &Radio, next: Option<&Radio>) -> Vec<Message> {
        let key = prior.key;
        let next = next.filter(|r| r.view.modem == prior.view.modem);
        if next.is_some_and(|r| r.key != key) {
            // A card replacement on a continuing MM modem has its own
            // ordered failure and removal contract for the old grant.
            return self.withdraw_line(key);
        }
        // OfModem.stop and sync_ifaces both drop children without signals.
        // An interface outage keeps the same card's delivery settings and
        // consumed paths. Never retain a pending Send, Get or unfinished RX.
        let pending = if self.pending(key).is_some() {
            self.pending.take()
        } else {
            None
        };
        if next.is_some() {
            let drafts = self
                .terminal
                .iter()
                .filter(|t| t.key == key)
                .map(|t| &t.draft);
            let received = self
                .incoming
                .iter()
                .filter_map(|(path, rx)| (rx.key == key && rx.consumed).then_some(path));
            for path in drafts
                .chain(received)
                .chain(pending.as_ref().map(|p| &p.draft))
            {
                self.seen.entry(path.clone()).or_insert(key);
            }
            self.incoming.retain(|_, rx| rx.key != key);
        } else {
            self.forget_line(key);
        }
        self.terminal.retain(|t| t.key != key);
        Vec::new()
    }
}

fn valid_destination(number: &str) -> bool {
    if number.len() > 64 {
        return false;
    }
    let mut digits = number.bytes().filter(|b| *b != b' ').peekable();
    digits.next_if_eq(&b'+');
    let mut count = 0;
    for digit in digits {
        if !digit.is_ascii_digit() {
            return false;
        }
        count += 1;
    }
    (1..=20).contains(&count)
}

fn fresh_draft(path: &ObjectPath, before: &[ObjectPath], after: &[ObjectPath]) -> bool {
    path.strip_prefix("/org/freedesktop/ModemManager1/SMS/")
        .is_some_and(|s| !s.is_empty() && !s.contains('/'))
        && !before.contains(path)
        && after.iter().filter(|candidate| *candidate == path).count() == 1
}

#[test]
fn create_is_not_permission_to_send_an_existing_or_ambiguous_path() {
    let draft: ObjectPath = "/org/freedesktop/ModemManager1/SMS/7".into();
    let list = std::slice::from_ref(&draft);
    assert!(fresh_draft(&draft, &[], list));
    assert!(!fresh_draft(&draft, list, list));
    assert!(!fresh_draft(&draft, &[], &[]));
    assert!(!fresh_draft(&draft, &[], &[draft.clone(), draft.clone()]));
    let invalid: ObjectPath = "/org/freedesktop/ModemManager1/SMS/7/sub".into();
    assert!(!fresh_draft(&invalid, &[], std::slice::from_ref(&invalid)));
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
            (OF_SMS, "GetProperties") => {
                let path = request.path().ok_or_else(invalid)?;
                Ok(reply.append1(
                    self.messages
                        .properties_at(key, &path)
                        .ok_or_else(unavailable)?,
                ))
            }
            (OF_SMS, "Cancel") => {
                Err(("org.ofono.Error.AccessDenied", "submission already started").into())
            }
            (OF_MSG, "GetProperties") => {
                Ok(reply.append1(radio.view.map(OF_MSG).ok_or_else(unavailable)?))
            }
            (OF_MSG, "GetMessages") => Ok(reply.append1(self.messages.listing(key))),
            (OF_MSG, "SetProperty") => {
                let name = request.read1::<&str>().map_err(|_| invalid())?;
                match name {
                    "Bearer" | "ServiceCenterAddress" | "Alphabet" => {
                        return Err(of_error(Error::Unsupported));
                    }
                    "UseDeliveryReports" => {}
                    _ => return Err(of_error(Error::InvalidArgs)),
                }
                let (_, Variant(report)) = request
                    .read2::<String, Variant<bool>>()
                    .map_err(|_| of_error(Error::InvalidArgs))?;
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
                            .append2(name.to_owned(), value(report)),
                    )
                    .map_err(|_| unavailable())?;
                }
                Ok(reply)
            }
            _ => Err(of_error(Error::Unsupported)),
        }
    }

    fn drafts(&self, modem: &ObjectPath) -> std::result::Result<Vec<ObjectPath>, MethodErr> {
        let proxy = pinned::proxy(self.bus, self.peer.owner, modem);
        let (paths,): (Vec<ObjectPath>,) =
            proxy.method_call(MESSAGING, "List", ()).map_err(remote)?;
        Ok(paths)
    }

    pub(super) fn begin_create(
        &self,
        request: &Message,
        key: Binding,
        modem: &ObjectPath,
    ) -> std::result::Result<(Vec<ObjectPath>, u32), MethodErr> {
        self.messages.begin_create(
            request,
            key,
            self.deferred.busy_create(),
            || self.check(key, "submit", None).map(|path| path == *modem),
            || self.drafts(modem),
            |fields| self.defer_create(key, modem, fields),
        )
    }

    pub fn reply(&mut self, message: &Message) -> Result<()> {
        if let Some(event) = receipt::reply(self, message) {
            send(self.bus, event)?;
        }
        Ok(())
    }

    pub fn expire(&mut self) -> Result<()> {
        if let Some(event) = self.messages.expire_at(Instant::now()) {
            send(self.bus, event)?;
        }
        Ok(())
    }

    pub fn incoming(&mut self, message: &Message) -> Result<()> {
        // MM may delete a remembered path while only MessageManager is
        // absent. A deletion retires metadata and never admits an arrival.
        let deleted = message.member().as_deref() == Some("Deleted");
        let Some(radio) = self.radios.values().find(|r| {
            Some(&*r.view.modem) == message.path().as_deref()
                && (deleted || r.view.properties.contains_key(OF_MSG))
        }) else {
            return Ok(());
        };
        let path = message.read1::<ObjectPath>().map_err(|_| Fail::Shape)?;
        if deleted {
            if let Some(removed) = self.messages.deleted(radio.key, &path) {
                return send(self.bus, removed);
            }
            return Ok(());
        }
        if self
            .messages
            .pending(radio.key)
            .is_some_and(|p| p.draft == path)
            || self
                .messages
                .terminal
                .iter()
                .any(|t| t.key == radio.key && t.draft == path)
        {
            return Ok(());
        }
        let (_, received) = message
            .read2::<ObjectPath, bool>()
            .map_err(|_| Fail::Shape)?;
        if !received
            || !path.starts_with("/org/freedesktop/ModemManager1/SMS/")
            || self.messages.seen.get(&path) == Some(&radio.key)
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
                consumed: false,
            },
        );
        self.receive(&path)
    }

    pub fn receive_update(&mut self, message: &Message) -> Result<()> {
        let Some(path) = message.path() else {
            return Ok(());
        };
        if self
            .messages
            .pending
            .as_ref()
            .is_some_and(|p| p.draft == path)
        {
            if let Some(event) = receipt::backend_state(self, message) {
                send(self.bus, event)?;
            }
            return Ok(());
        }
        self.receive(&path.into_static())
    }

    fn receive(&mut self, path: &ObjectPath) -> Result<()> {
        let Some(entry) = self.messages.incoming.get(path).filter(|p| !p.consumed) else {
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
        if !self
            .messages
            .incoming
            .get_mut(path)
            .unwrap()
            .take_text(unsigned("State"), unsigned("PduType"))
        {
            return Ok(());
        }
        let field = |name| {
            props
                .get(name)
                .filter(|p| p.0.arg_type() == ArgType::String)
                .and_then(|v| v.0.as_str())
        };
        // A missing text field on an unsupported delivery is local to
        // this object and must not tear down the other line.
        let (Some(sender), Some(text)) = (field("Number"), field("Text")) else {
            return Ok(());
        };
        if sender.len() > 256 || text.len() > 256 * 1024 {
            return Ok(());
        }
        if text.is_empty() {
            // A binary payload has no oFono text representation. A
            // genuinely empty, completed text delivery is still a message.
            if let Some(data) = props.get("Data") {
                if &*data.0.signature() != "ay"
                    || !data
                        .0
                        .as_iter()
                        .is_some_and(|mut bytes| bytes.next().is_none())
                {
                    return Ok(());
                }
            }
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
        let mut fields = Props::from([("Sender".into(), value(sender.to_owned()))]);
        if let Some((sent, local)) = timestamp::received(field("Timestamp").unwrap_or("")) {
            fields.insert("SentTime".into(), value(sent));
            fields.insert("LocalSentTime".into(), value(local));
        }
        if self.check(key, "sms", Some(path)).is_err() {
            self.messages.incoming.remove(path);
            return Ok(());
        }
        send(
            self.bus,
            signal(&self.radios[&key.slot].path(), OF_MSG, kind).append2(text.to_owned(), fields),
        )
    }
}

#[cfg(test)]
#[path = "sms_progress.rs"]
mod progress;

#[cfg(test)]
#[path = "sms_state.rs"]
mod state;
