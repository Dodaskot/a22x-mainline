//! Async SMS state reads. Each Get lives inside one pending child. A
//! replacement child cannot inherit its serial, trigger or time budget.
use super::*;

pub(super) struct Read {
    serial: u32,
    pub(super) due: Instant,
    signal: Option<u32>,
    superseded: bool,
}

pub(super) trait Port {
    fn owner(&self) -> &str;
    fn now(&self) -> Instant;
    fn queue(&self) -> &Messages;
    fn queue_mut(&mut self) -> &mut Messages;
    fn current(&self, item: &Pending, op: &str) -> bool;
    fn get(&self, request: Message) -> Option<u32>;
}

impl Port for Bridge<'_> {
    fn owner(&self) -> &str {
        self.peer.owner
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn queue(&self) -> &Messages {
        &self.messages
    }
    fn queue_mut(&mut self) -> &mut Messages {
        &mut self.messages
    }
    fn current(&self, item: &Pending, op: &str) -> bool {
        self.radios.get(&item.key.slot).is_some_and(|radio| {
            radio.key == item.key
                && radio.path() == item.radio
                && self.check(item.key, op, Some(&item.draft)).is_ok()
        })
    }
    fn get(&self, request: Message) -> Option<u32> {
        self.bus.send(request).ok()
    }
}

fn failed(io: &mut impl Port) -> Option<Message> {
    io.queue_mut().finish(Completion::Failed)
}

fn submission_state(io: &mut impl Port, signal: Option<u32>) -> Option<Message> {
    let item = io.queue().pending.as_ref()?;
    if !io.owner().starts_with(':') || io.now() >= item.deadline || !io.current(item, "sms") {
        return failed(io);
    }
    let Ok(mut request) = Message::new_method_call(io.owner(), &*item.draft, PROPS, "Get") else {
        return failed(io);
    };
    request.set_auto_start(false);
    let now = io.now();
    if now >= item.deadline {
        return failed(io);
    }
    // Preserve the pinned reader's two-second limit within the original
    // Send window. Neither a signal nor a read can extend that window.
    let due = item.deadline.min(now + Duration::from_secs(2));
    let Some(serial) = io.get(request.append2(SMS, "State")) else {
        return failed(io);
    };
    io.queue_mut().pending.as_mut()?.read = Some(Read {
        serial,
        due,
        signal,
        superseded: false,
    });
    None
}

fn state(message: &Message) -> std::result::Result<Option<u32>, ()> {
    if message.msg_type() == MessageType::Error {
        return match remote_error(message).as_ref().and_then(dbus::Error::name) {
            Some("org.freedesktop.DBus.Error.UnknownProperty") => Ok(None),
            _ => Err(()),
        };
    }
    if message.iter_init().next() {
        return Err(());
    }
    message
        .read1::<Variant<u32>>()
        .map(|Variant(code)| Some(code))
        .map_err(|_| ())
}

pub(super) fn reply(io: &mut impl Port, message: &Message) -> Option<Message> {
    let sender = message.sender()?;
    if &*sender != io.owner()
        || !matches!(
            message.msg_type(),
            MessageType::MethodReturn | MessageType::Error
        )
    {
        return None;
    }
    let serial = message.get_reply_serial()?;
    let now = io.now();
    let item = io.queue_mut().pending.as_mut()?;
    // A retired child's reply must not publish a verdict on its successor,
    // even if the successor's timer elapsed between expire and dispatch.
    let reading = item.read.as_ref().is_some_and(|r| r.serial == serial);
    if !reading && item.serial != Some(serial) {
        return None;
    }
    if now >= item.due() {
        return failed(io);
    }
    if !reading {
        return match item.take_ack(&sender, message)? {
            Acknowledgement::Inspect if item.read.is_none() => submission_state(io, None),
            Acknowledgement::Inspect => None,
            Acknowledgement::Rejected => failed(io),
        };
    }
    let read = item.read.take()?;
    let Ok(actual) = state(message) else {
        return failed(io);
    };
    // A newer signal invalidates the first snapshot. Read once for the
    // latest notification, keeping at most one Get in flight.
    if read.superseded {
        return submission_state(io, read.signal);
    }
    let op = if actual == Some(5) && !gate::Policy::TEST {
        "sms-confirm"
    } else {
        "sms"
    };
    let current = io.current(io.queue().pending.as_ref()?, op);
    let at = io.now();
    if !current || at >= read.due {
        return failed(io);
    }
    let queue = io.queue_mut();
    let outcome = queue.pending.as_mut()?.observe(read.signal, actual, at);
    queue.finish(outcome)
}

pub(super) fn backend_state(io: &mut impl Port, message: &Message) -> Option<Message> {
    let path = message.path()?;
    if message.sender().as_deref() != Some(io.owner()) || io.queue().pending.as_ref()?.draft != path
    {
        return None;
    }
    let Ok((iface, changed, invalidated)) = message.read3::<String, Props, Vec<String>>() else {
        return failed(io);
    };
    if iface != SMS {
        return None;
    }
    let signal = match changed.get("State") {
        Some(value) => match value.0.as_any().downcast_ref::<u32>() {
            Some(code) => Some(*code),
            None => return failed(io),
        },
        None if invalidated.iter().any(|name| name == "State") => None,
        None => return None,
    };
    let now = io.now();
    let item = io.queue_mut().pending.as_mut()?;
    if now >= item.due() || (item.sending && signal == Some(0)) {
        return failed(io);
    }
    if submission::unrelated(signal) {
        // A Get initiated before this notification cannot prove SENT.
        // Keep the original Send deadline and any observed State=4.
        item.read = None;
        return None;
    }
    item.sending |= signal == Some(4);
    if let Some(read) = &mut item.read {
        read.signal = signal;
        read.superseded = true;
        return None;
    }
    submission_state(io, signal)
}
