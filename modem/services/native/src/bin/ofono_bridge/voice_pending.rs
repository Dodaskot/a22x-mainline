//! One voice command is outstanding on the shared radio. A Dial owns two
//! distinct MM serials and deadlines. Only its new outgoing draft can enter
//! Start, and no notification, inventory refresh or timeout starts a call.
use super::*;
use crate::deferred::Ticket;

#[cfg(test)]
#[path = "voice_pending_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "voice_release_tests.rs"]
mod release_tests;

pub(crate) fn handles(request: &Message) -> bool {
    matches!(
        (request.interface().as_deref(), request.member().as_deref()),
        (
            Some(OF_VOICE),
            Some("Dial" | "HangupAll" | "SendTones" | "HoldAndAnswer" | "ReleaseAndAnswer")
        ) | (Some(OF_CALL), Some("Answer" | "Hangup"))
    )
}

pub(super) enum Step {
    Create(BTreeSet<ObjectPath>),
    Start(ObjectPath),
    Control {
        member: &'static str,
        source: ObjectPath,
        public: ObjectPath,
        waiting: Option<(ObjectPath, ObjectPath)>,
    },
}

impl Step {
    pub(super) fn control(
        calls: &Calls,
        key: Binding,
        member: &'static str,
        source: &ObjectPath,
        waiting: Option<&ObjectPath>,
    ) -> ActionResult<Self> {
        let public = |path: &ObjectPath| {
            calls
                .items
                .get(path)
                .filter(|c| c.key == key)
                .map(|c| c.path.clone())
                .ok_or_else(unavailable)
        };
        Ok(Self::Control {
            member,
            source: source.clone(),
            public: public(source)?,
            waiting: match waiting {
                Some(w) => Some((w.clone(), public(w)?)),
                None => None,
            },
        })
    }

    fn target(&self) -> Option<&ObjectPath> {
        match self {
            Self::Create(_) => None,
            Self::Start(source) | Self::Control { source, .. } => Some(source),
        }
    }
}

struct Job {
    ticket: Ticket,
    step: Step,
    ended: bool,
}

// Drain already queued replies first, without keeping an ended call
// visible indefinitely on a busy bus. A late ACK cannot add a reason
// retroactively to a removed public object.
const RELEASE_TURNS: u8 = 64;

struct End {
    key: Binding,
    source: ObjectPath,
    public: ObjectPath,
    turns: u8,
}

#[derive(Default)]
pub(crate) struct Queue {
    job: Option<Job>,
    // Unknown CreateCall has no proven child, Unknown Start has exactly
    // one. A new generation or a missing child never proves its termination.
    uncertain: Option<(Binding, Option<ObjectPath>)>,
    release: Option<End>,
}

impl Queue {
    pub(crate) fn quiet(&self) -> bool {
        self.job.is_none() && self.uncertain.is_none() && self.release.is_none()
    }

    pub(super) fn available(&self) -> ActionResult<()> {
        if self.job.is_some() {
            Err(of_error(Error::InProgress))
        } else {
            Ok(())
        }
    }

    fn check_dial(&self) -> ActionResult<()> {
        self.available()?;
        if self.uncertain.is_some() {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) fn hangup_all_target(
        &self,
        calls: &Calls,
        key: Binding,
    ) -> ActionResult<Option<(ObjectPath, &'static str)>> {
        if self.job.as_ref().is_some_and(|job| job.ticket.key == key) {
            return Err(of_error(Error::InProgress));
        }
        let mut matching = calls
            .items
            .iter()
            .filter(|(_, call)| call.key == key && call.fields.state != "waiting");
        let Some((source, _)) = matching.next() else {
            if self.uncertain.as_ref().is_some_and(|(k, _)| *k == key) {
                return Err(unavailable());
            }
            return Ok(None);
        };
        if matching.next().is_some() {
            return Err(of_error(Error::Unsupported));
        }
        self.available()?;
        Ok(Some((source.clone(), "Hangup")))
    }

    pub(super) fn control_target(
        &self,
        calls: &Calls,
        key: Binding,
        path: &str,
        method: &str,
    ) -> ActionResult<(ObjectPath, &'static str)> {
        let (source, call) = calls
            .items
            .iter()
            .find(|(_, c)| c.key == key && c.path == path)
            .ok_or_else(unavailable)?;
        let action = match method {
            "Answer" if call.fields.state == "incoming" => "Accept",
            "Hangup" => "Hangup",
            _ => return Err(unavailable()),
        };
        self.available()?;
        Ok((source.clone(), action))
    }

    pub(crate) fn wait(&self, now: Instant) -> Duration {
        if self.release.is_some() {
            return Duration::ZERO;
        }
        self.job.as_ref().map_or(Duration::from_secs(60), |j| {
            j.ticket.deadline.saturating_duration_since(now)
        })
    }

    fn take(&mut self, owner: &str, message: &Message) -> Option<Job> {
        if !self.job.as_ref()?.ticket.matches(owner, message) {
            return None;
        }
        let job = self.job.take()?;
        // Keep the exact Start fenced while its callback reads the call.
        // It may be our only observation of a settled TERMINATED child
        // before MM removes it. A failed read is not such an observation.
        if matches!(job.step, Step::Start(_)) {
            self.retain(&job);
        }
        Some(job)
    }

    fn start_binding(&self, source: &ObjectPath) -> Option<Binding> {
        if let Some(job) = &self.job {
            if !job.ended && matches!(&job.step, Step::Start(path) if path == source) {
                return Some(job.ticket.key);
            }
        }
        self.uncertain
            .as_ref()
            .filter(|(_, path)| path.as_ref() == Some(source))
            .map(|(key, _)| *key)
    }

    pub(super) fn terminal_probe(&self, source: &ObjectPath, state: i32) -> Option<Binding> {
        if state == 7 {
            self.start_binding(source)
        } else {
            None
        }
    }

    fn retain(&mut self, job: &Job) {
        if !job.ended && matches!(job.step, Step::Create(_) | Step::Start(_)) {
            self.uncertain = Some((job.ticket.key, job.step.target().cloned()));
        }
    }

    pub(super) fn settled(&mut self, key: Binding, source: &ObjectPath) {
        if self
            .uncertain
            .as_ref()
            .is_some_and(|(k, path)| *k == key && path.as_ref() == Some(source))
        {
            self.uncertain = None;
        }
        if let Some(job) = self
            .job
            .as_mut()
            .filter(|j| j.ticket.key == key && j.step.target() == Some(source))
        {
            job.ended = true;
        }
    }

    pub(super) fn awaiting_release(
        &mut self,
        key: Binding,
        path: &ObjectPath,
        exported: &ObjectPath,
    ) -> bool {
        let Some(job) = self.job.as_ref().filter(|j| j.ticket.key == key) else {
            return false;
        };
        if matches!(&job.step, Step::Control{member:"Hangup"|"HangupAndAccept",source,public,..}
            if source==path && public==exported)
        {
            self.release.get_or_insert_with(|| End {
                key,
                source: path.clone(),
                public: exported.clone(),
                turns: RELEASE_TURNS,
            });
            return true;
        }
        false
    }

    fn retired(&mut self, idle: bool) -> Option<End> {
        let end = self.release.as_mut()?;
        if !idle && end.turns > 0 {
            end.turns -= 1;
            return None;
        }
        self.release.take()
    }

    fn stop(&mut self, error: MethodErr) -> Option<Message> {
        let job = self.job.take()?;
        self.retain(&job);
        Some(job.ticket.answer(Err(error)))
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<Message> {
        if now < self.job.as_ref()?.ticket.deadline {
            return None;
        }
        self.stop(of_error(Error::Timeout))
    }
    pub(crate) fn withdraw(&mut self, key: Binding) -> Option<Message> {
        if self.job.as_ref()?.ticket.key != key {
            return None;
        }
        self.stop(unavailable())
    }
    pub(crate) fn lost(&mut self) -> Option<Message> {
        self.stop(unavailable())
    }

    fn finish(
        &mut self,
        mut job: Job,
        message: &Message,
        result: ActionResult<Outcome>,
        now: Instant,
    ) -> Option<Message> {
        match result {
            Ok(Outcome::AwaitStart(source, serial)) => {
                // A new one-shot serial and LONG for the dispatched Start.
                // No argument text is retained. The old serial no longer matches.
                job.ticket.start_sent(serial, now);
                job.step = Step::Start(source);
                self.job = Some(job);
                None
            }
            Ok(Outcome::Answer(response)) if now < job.ticket.deadline => {
                if let Step::Start(source) = &job.step {
                    if response.is_none() || self.start_binding(source) != Some(job.ticket.key) {
                        return Some(job.ticket.answer(Err(unavailable())));
                    }
                    self.uncertain = None;
                }
                Some(job.ticket.answer(Ok(response)))
            }
            other => {
                let error = other.err().unwrap_or_else(|| of_error(Error::Timeout));
                // Start already has its fence from take(). Never restore
                // it after a settled end observed during the callback.
                if matches!(job.step, Step::Create(_))
                    && (error.errorname().ends_with(".Timedout")
                        || error.errorname().ends_with(".Failed")
                        || (message.msg_type() == MessageType::MethodReturn
                            && gate::draft_reply(message).is_none()))
                {
                    self.retain(&job);
                }
                Some(job.ticket.answer(Err(error)))
            }
        }
    }
}

fn call_path(path: &ObjectPath) -> bool {
    path.strip_prefix("/org/freedesktop/ModemManager1/Call/")
        .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}

// D18 asks MM even when no CallAdded has reached the adapter yet. An
// empty projection alone cannot prove that HangupAll has nothing to do.
// Never adopt a new MT as a command target during this read-only check.
pub(super) fn confirm_empty_hangup(
    key: Binding,
    mut line: impl FnMut(Binding) -> ActionResult<ObjectPath>,
    mut list: impl FnMut(&ObjectPath) -> ActionResult<Vec<ObjectPath>>,
    mut state: impl FnMut(&ObjectPath) -> ActionResult<i32>,
) -> ActionResult<()> {
    let modem = line(key)?;
    let mut empty = || {
        let mut seen = BTreeSet::new();
        let paths = list(&modem)?;
        for path in &paths {
            if !call_path(path) || !seen.insert(path) {
                return Err(unavailable());
            }
            match state(path)? {
                7 => (),
                0..=6 => return Ok(false),
                _ => return Err(unavailable()),
            }
        }
        Ok(true)
    };
    // A new MT may appear between ListCalls and the last State read.
    // Only recheck a successful empty observation. Never retry an error.
    let idle = empty()? && empty()?;
    if line(key)? != modem {
        return Err(unavailable());
    }
    if !idle {
        return Err(of_error(Error::InProgress));
    }
    Ok(())
}

// ListCalls and the next Get can straddle object removal. This is the
// same missing target as an empty inventory, not a failed CreateCall.
// In particular this classification never applies to a command reply.
fn call_read_error(error: dbus::Error) -> MethodErr {
    if error.name() == Some("org.freedesktop.DBus.Error.UnknownObject") {
        unavailable()
    } else {
        remote(error)
    }
}

fn draft(
    path: &ObjectPath,
    before: &BTreeSet<ObjectPath>,
    direction: i32,
    state: i32,
) -> ActionResult<bool> {
    if before.contains(path) || direction != 2 || !call_path(path) {
        return Err(unavailable());
    }
    match state {
        0 => Ok(true),
        // Another client can advance a freshly created outgoing call.
        // As in D18, report the already-live path without another Start.
        1 | 2 | 4 | 5 => Ok(false),
        _ => Err(unavailable()),
    }
}

pub(super) enum Outcome {
    AwaitStart(ObjectPath, u32),
    Answer(Option<ObjectPath>),
}

// An ACK for one child cannot authorize another public object, even on
// the same slot and modem. Only an observed release can lack a live view.
fn same_target(
    expected: &ObjectPath,
    visible: Option<&ObjectPath>,
    releasing: bool,
    bound: impl FnOnce() -> bool,
    ended: impl FnOnce() -> bool,
) -> bool {
    match visible {
        Some(path) => path == expected && bound(),
        None => releasing && ended(),
    }
}

impl Calls {
    fn control_present(
        &self,
        ticket: &Ticket,
        source: &ObjectPath,
        public: &ObjectPath,
        releasing: bool,
    ) -> ActionResult<bool> {
        match self.items.get(source) {
            Some(call)
                if call.key == ticket.key
                    && call.radio == ticket.radio
                    && call.path == *public
                    && (!releasing || call.release_sent) =>
            {
                Ok(true)
            }
            // A completed release may already have removed this exact child.
            // same_target will require independent evidence of termination.
            None if releasing => Ok(false),
            _ => Err(unavailable()),
        }
    }

    fn acknowledge(
        &mut self,
        ticket: &Ticket,
        source: &ObjectPath,
        public: &ObjectPath,
        releasing: bool,
    ) -> ActionResult<bool> {
        let present = self.control_present(ticket, source, public, releasing)?;
        if present && releasing {
            self.items
                .get_mut(source)
                .ok_or_else(unavailable)?
                .release_accepted = true;
        }
        Ok(present)
    }

    /// Commit only after the final authority read. Use the same timestamp
    /// as Queue::finish, including when a slow read crosses the deadline.
    fn finish_release(
        &mut self,
        job: &Job,
        result: &mut ActionResult<Outcome>,
        at: Instant,
        ended: bool,
        mut emit: impl FnMut(Message) -> Result<()>,
    ) -> Result<Option<Binding>> {
        let Step::Control {
            member: "Hangup" | "HangupAndAccept",
            source,
            public,
            ..
        } = &job.step
        else {
            return Ok(None);
        };
        let accepted = matches!(result, Ok(Outcome::Answer(None))) && at < job.ticket.deadline;
        let present = if accepted {
            self.acknowledge(&job.ticket, source, public, true)
        } else {
            self.control_present(&job.ticket, source, public, true)
        };
        match present {
            Err(error) => {
                if result.is_ok() {
                    *result = Err(error);
                }
                return Ok(None);
            }
            Ok(true) if ended => (),
            _ => return Ok(None),
        }
        if accepted {
            emit(self.items[source].local_reason())?;
        }
        self.remove(source, emit)
    }

    fn outgoing(&self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<&ObjectPath> {
        self.items
            .get(source)
            .filter(|c| {
                c.key == ticket.key
                    && c.radio == ticket.radio
                    && matches!(c.fields.state, "dialing" | "alerting" | "active" | "held")
            })
            .map(|c| &c.path)
            .ok_or_else(unavailable)
    }
}

impl Bridge<'_> {
    fn live_path(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<Outcome> {
        self.update_call(source.clone())
            .map_err(|_| unavailable())?;
        let path = self.calls.outgoing(ticket, source)?;
        if self.read_i32(source, "Direction")? != 2
            || self.check(ticket.key, "voice", Some(source))? != ticket.modem
        {
            return Err(unavailable());
        }
        Ok(Outcome::Answer(Some(path.clone())))
    }

    fn ended_now(&self, ticket: &Ticket, source: &ObjectPath) -> bool {
        let Some(radio) = self
            .radios
            .get(&ticket.key.slot)
            .filter(|r| r.key == ticket.key)
        else {
            return false;
        };
        // A release ACK can refer to an object already retired by
        // update_call. Legacy inventories retain an attempt bit even on
        // an ended call. This check is only for that ACK, it never clears
        // the unknown-dial fence (which requires a settled child).
        let bound = || {
            self.call_binding(source, Some(radio))
                .is_ok_and(|o| o.is_some_and(|(key, _)| key == ticket.key))
        };
        if !bound() {
            return false;
        }
        let proxy = pinned::proxy(self.bus, self.peer.owner, source);
        let observed: std::result::Result<(dbus::arg::Variant<i32>,), _> =
            proxy.method_call(PROPS, "Get", (CALL, "State"));
        matches!(observed, Ok((dbus::arg::Variant(7),))) && bound()
    }
}

// Keep inventory and both decisions (CreateCall, then possibly Start) in
// one path. Only the transport and live observations differ in tests.
pub(super) trait DialPort {
    fn published(&self) -> (&Queue, &Calls);
    fn line(&self, key: Binding, target: Option<&ObjectPath>) -> ActionResult<ObjectPath>;
    fn visit(&self, f: impl FnMut(&ObjectPath, ObjectPath) -> ActionResult<()>)
        -> ActionResult<()>;
    fn read_i32(&self, path: &ObjectPath, prop: &str) -> ActionResult<i32>;
    fn create(&mut self, key: Binding, modem: &ObjectPath, fields: Props) -> ActionResult<u32>;
    fn client(&self, ticket: &Ticket) -> bool;
    fn start(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<u32>;
    fn live(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<Outcome>;

    fn inventory(
        &self,
        selected: Option<(&ObjectPath, &str)>,
    ) -> ActionResult<BTreeSet<ObjectPath>> {
        let mut history = BTreeSet::new();
        self.visit(|modem, path| {
            if !call_path(&path) {
                return Err(unavailable());
            }
            if let Some((_, expected)) = selected.filter(|(source, _)| **source == path) {
                if &**modem != expected || !history.insert(path) {
                    return Err(unavailable());
                }
            } else if self.read_i32(&path, "State")? != 7 || !history.insert(path) {
                return Err(of_error(if selected.is_some() {
                    Error::Unsupported
                } else {
                    Error::InProgress
                }));
            }
            Ok(())
        })?;
        if selected.is_some_and(|(source, _)| !history.contains(source)) {
            return Err(unavailable());
        }
        Ok(history)
    }

    fn dial(&mut self, request: &Message, key: Binding) -> ActionResult<(Step, u32)> {
        let (number, clir) = request.read2::<String, String>().map_err(|_| invalid())?;
        if !number_valid(&number) {
            return Err((
                "org.ofono.Error.InvalidFormat",
                "number must match [+][0-9*#]{1,80}",
            )
                .into());
        }
        match clir.as_str() {
            "" | "default" => (),
            "enabled" | "disabled" => return Err(of_error(Error::Unsupported)),
            _ => return Err(of_error(Error::InvalidArgs)),
        }
        let (queue, calls) = self.published();
        queue.check_dial()?;
        if !calls.items.is_empty() {
            return Err(of_error(Error::InProgress));
        }
        let modem = self.line(key, None)?;
        // Stock clients and a previous adapter may have their own drafts.
        // Even after a restart an unstarted object is never ours to start.
        let history = self.inventory(None)?;
        if self.line(key, None)? != modem {
            return Err(unavailable());
        }
        let fields = Props::from([("number".into(), value(number))]);
        let serial = self.create(key, &modem, fields)?;
        Ok((Step::Create(history), serial))
    }

    fn created_call(
        &mut self,
        ticket: &Ticket,
        before: &BTreeSet<ObjectPath>,
        message: &Message,
    ) -> ActionResult<Outcome> {
        let source = gate::draft_reply(message).ok_or_else(unavailable)?;
        self.inventory(Some((&source, &ticket.modem)))?;
        let direction = self.read_i32(&source, "Direction")?;
        let state = self.read_i32(&source, "State")?;
        if !draft(&source, before, direction, state)? {
            return self.live(ticket, &source);
        }
        if !self.client(ticket)
            || self.published().1.items.contains_key(&source)
            || self.line(ticket.key, Some(&source))? != ticket.modem
        {
            return Err(unavailable());
        }
        let latest = self.read_i32(&source, "State")?;
        if !draft(&source, before, direction, latest)? {
            return self.live(ticket, &source);
        }
        // The client may have left or a card may have changed during the
        // last property read. MM still checks the exact target at Invoke.
        if self.line(ticket.key, Some(&source))? != ticket.modem || !self.client(ticket) {
            return Err(unavailable());
        }
        let serial = self.start(ticket, &source)?;
        Ok(Outcome::AwaitStart(source, serial))
    }
}

impl DialPort for Bridge<'_> {
    fn published(&self) -> (&Queue, &Calls) {
        (&self.voice_work, &self.calls)
    }
    fn line(&self, key: Binding, target: Option<&ObjectPath>) -> ActionResult<ObjectPath> {
        self.check(
            key,
            if target.is_some() { "control" } else { "voice" },
            target,
        )
    }
    fn visit(
        &self,
        mut f: impl FnMut(&ObjectPath, ObjectPath) -> ActionResult<()>,
    ) -> ActionResult<()> {
        for line in self
            .radios
            .values()
            .filter(|r| r.view.properties.contains_key(OF_VOICE))
        {
            for path in self.call_list(&line.view.modem)? {
                f(&line.view.modem, path)?;
            }
        }
        Ok(())
    }
    fn read_i32(&self, path: &ObjectPath, prop: &str) -> ActionResult<i32> {
        let proxy = pinned::proxy(self.bus, self.peer.owner, path);
        let (v,): (dbus::arg::Variant<i32>,) = proxy
            .method_call(PROPS, "Get", (CALL, prop))
            .map_err(call_read_error)?;
        Ok(v.0)
    }
    fn create(&mut self, key: Binding, modem: &ObjectPath, fields: Props) -> ActionResult<u32> {
        self.defer_call_creation(key, modem, fields)
    }
    fn client(&self, ticket: &Ticket) -> bool {
        self.dial_client(ticket)
    }
    fn start(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<u32> {
        self.defer_control(ticket.key, source, "Start", Some(ticket.deadline))
    }
    fn live(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<Outcome> {
        self.live_path(ticket, source)
    }
}

impl Bridge<'_> {
    fn voice_outcome(
        &mut self,
        job: &Job,
        message: &Message,
        release_end: &mut bool,
    ) -> ActionResult<Outcome> {
        let ticket = &job.ticket;
        let current = self.current_ticket(ticket, "voice");
        ticket.validate(current, message, Instant::now())?;
        match &job.step {
            Step::Create(before) => self.created_call(ticket, before, message),
            _ if !gate::empty_reply(message) => Err(unavailable()),
            Step::Start(_) if job.ended => Err(unavailable()),
            Step::Start(source) => self.live_path(ticket, source),
            Step::Control {
                member,
                source,
                public,
                waiting,
            } => {
                if let Some((other, expected)) = waiting {
                    if !self.calls.items.get(other).is_some_and(|c| {
                        c.key == ticket.key && c.radio == ticket.radio && c.path == *expected
                    }) {
                        return Err(unavailable());
                    }
                    self.check(ticket.key, "voice", Some(other))?;
                }
                let releasing = matches!(*member, "Hangup" | "HangupAndAccept");
                if self
                    .calls
                    .control_present(ticket, source, public, releasing)?
                {
                    self.read_call(
                        source.clone(),
                        releasing.then_some(ticket.key),
                        releasing.then_some(release_end),
                    )
                    .map_err(|_| unavailable())?;
                }
                let visible = self.calls.items.get(source).map(|call| &call.path);
                if !same_target(
                    public,
                    visible,
                    releasing,
                    || {
                        self.check(ticket.key, "voice", Some(source)).as_ref().ok()
                            == Some(&ticket.modem)
                    },
                    || job.ended || self.ended_now(ticket, source),
                ) || !self.current_ticket(ticket, "voice")
                {
                    return Err(unavailable());
                }
                if *member == "SendDtmf" && Instant::now() < ticket.deadline {
                    // Only a new explicit request may enqueue another sequence.
                    self.calls
                        .items
                        .get_mut(source)
                        .ok_or_else(unavailable)?
                        .operation_pending = false;
                }
                Ok(Outcome::Answer(None))
            }
        }
    }

    pub(crate) fn voice_idle(&mut self, idle: bool) -> Result<()> {
        if let Some(End {
            key,
            source: path,
            public,
            ..
        }) = self.voice_work.retired(idle)
        {
            if self
                .calls
                .items
                .get(&path)
                .is_some_and(|c| c.key == key && c.path == public)
            {
                self.remove_call(&path)?;
            }
        }
        Ok(())
    }

    pub(crate) fn voice_reply(&mut self, message: &Message) -> Result<bool> {
        let Some(job) = self.voice_work.take(self.peer.owner, message) else {
            return Ok(false);
        };
        let mut release_end = false;
        let mut result = self.voice_outcome(&job, message, &mut release_end);
        let start = matches!(job.step, Step::Start(_));
        let checked = Instant::now();
        let removed = self
            .calls
            .finish_release(&job, &mut result, checked, release_end, |m| {
                send(self.bus, m)
            })?;
        self.close_projection(removed)?;
        if let Some(reply) = self.voice_work.finish(job, message, result, checked) {
            send(self.bus, reply)?;
            if start {
                if let Some((key, Some(source))) = self.voice_work.uncertain.clone() {
                    // Some owners publish Ended before returning an
                    // explicit pre-dispatch failure. A read may settle
                    // that exact fence. No retry or DeleteCall is issued.
                    self.refresh_call(source, Some(key))?;
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn start_voice(&mut self, request: &Message) -> ActionResult<Option<Message>> {
        let path = request.path().ok_or_else(invalid)?;
        let iface = request.interface().ok_or_else(invalid)?;
        let method = request.member().ok_or_else(invalid)?;
        let (interfaces, _, binding) = self.discover(&path)?;
        if !interfaces.contains_key(&*iface) {
            return Err(MethodErr::no_interface(&*iface));
        }
        validate_with(request, &iface, &method, methods)?;
        let key = binding.ok_or_else(invalid)?;
        let line = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key && r.view.registered)
            .ok_or_else(unavailable)?;
        let modem = line.view.modem.clone();
        let radio = line.path();
        let (step, serial) = match (&*iface, &*method) {
            (OF_VOICE, "Dial") => self.dial(request, key)?,
            (OF_VOICE, "SendTones" | "HoldAndAnswer" | "ReleaseAndAnswer") => {
                self.extended_voice(request, key, &method)?
            }
            (OF_VOICE, "HangupAll") | (OF_CALL, "Answer" | "Hangup") => {
                let Some(control) = self.begin_control(request, key)? else {
                    return Ok(Some(request.method_return()));
                };
                control
            }
            _ => return Err(invalid()),
        };
        let mut ticket = Ticket::new(request, key, modem, serial);
        ticket.radio = radio;
        self.voice_work.job = Some(Job {
            ticket,
            step,
            ended: false,
        });
        Ok(None)
    }
}
