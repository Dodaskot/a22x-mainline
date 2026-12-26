use super::*;
use adapters::voice::{idle, Dispatch};

enum Driver {
    Mo(Box<mo::Driver>),
    Mt(Box<mt::Driver>),
    Group(Box<group::Driver>),
    Queued(Box<group::Queued>),
}
impl Driver {
    fn done(&self) -> bool {
        match self {
            Self::Mo(d) => d.done(),
            Self::Mt(d) => d.done(),
            Self::Group(d) => d.done(),
            Self::Queued(d) => d.done(),
        }
    }
    fn identity(&self) -> Option<&str> {
        match self {
            Self::Mo(d) => d.local_identity(),
            Self::Mt(d) => d.local_identity(),
            Self::Group(d) => d.local_identity(),
            Self::Queued(d) => d.local_identity(),
        }
    }
    fn deadline(&self) -> Option<u64> {
        match self {
            Self::Mo(d) => d.deadline_ns(),
            Self::Mt(d) => d.deadline_ns(),
            Self::Group(d) => d.deadline_ns(),
            Self::Queued(d) => d.deadline_ns(),
        }
    }
    fn peer_holds(&self) -> bool {
        match self {
            Self::Mo(d) => d.peer_holds(),
            Self::Mt(d) => d.peer_holds(),
            // The legs of a group report their own state.
            Self::Group(_) | Self::Queued(_) => false,
        }
    }
    fn deferred(&self) -> bool {
        match self {
            Self::Mo(d) => d.detached(),
            Self::Queued(d) => d.detached(),
            _ => false,
        }
    }
    fn blocked(&self) -> bool {
        match self {
            Self::Mo(d) => d.pending().is_some() || d.awaiting_permit(),
            Self::Queued(d) => d.blocked(),
            _ => false,
        }
    }
}
struct PendingFailure {
    epoch: u64,
    dialog: u64,
    deadline: u64,
}
struct PendingInvite {
    packet: String,
    deadline: u64,
    queue: VecDeque<String>,
}
#[derive(Default)]
pub(super) struct Calls {
    legs: BTreeMap<u64, Driver>,
    // Dialog numbers increase across registration epochs within this worker.
    // Closing a registration can precede a driver's last control receipts.
    closed_through: u64,
    held: BTreeMap<u64, VecDeque<String>>,
    permit: Option<(u64, u64)>,
    pending: Option<PendingInvite>,
    unannounced: Option<u64>,
    last: u64,
    last_leg: u64,
    /// The call whose peer was last reported to hold it.
    held_by_peer: Option<u64>,
    // At most one foreground single-call driver owns the shared version.
    // A detached MO may still absorb late responses but cannot claim it again.
    version_owner: Option<u64>,
    // The local leg finished before the worker delivered SessionLost.
    // Keep correlation only, never a packet or a failed operation to retry.
    failing: Option<PendingFailure>,
    /// Call-IDs answered with 486 here. A repeated INVITE is the same caller.
    refused: VecDeque<String>,
}
impl Calls {
    pub(super) fn farewell(&mut self) -> Vec<String> {
        let words = self.legs.values_mut().map(|leg| match leg {
            Driver::Mo(d) => d.farewell(),
            Driver::Mt(d) => d.farewell(),
            Driver::Queued(d) => d.farewell(),
            // Each of its packets leaves at once, through its own port.
            Driver::Group(_) => Vec::new(),
        });
        words.flatten().collect()
    }
    fn active(&self) -> Option<u64> {
        self.legs
            .iter()
            .find(|(_, d)| !d.deferred() && !d.done())
            .map(|(key, _)| *key)
    }
    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.legs
            .values()
            .filter_map(Driver::deadline)
            .chain(self.permit.map(|(_, t)| t))
            .chain(self.failing.as_ref().map(|f| f.deadline))
            .chain(self.pending.as_ref().map(|p| p.deadline))
            .min()
    }
    pub(super) fn failing(&self) -> bool {
        self.failing.is_some()
    }
    pub(super) fn release_deadline(&self, dialog: u64) -> Option<u64> {
        match self.legs.get(&dialog)? {
            Driver::Mo(driver) => driver.pending_release_deadline_ns(),
            Driver::Mt(driver) => driver.pending_release_deadline_ns(),
            _ => None,
        }
    }
    pub(super) fn close(&mut self, owner: Binding) -> Result<(), Error> {
        self.closed_through = self.last;
        self.failing = None;
        self.pending = None;
        self.unannounced = None;
        self.permit = None;
        self.held.clear();
        // A detached leg may still own the delayed clear-call-list receipt.
        for (&dialog, leg) in &mut self.legs {
            match leg {
                Driver::Mo(driver) if driver.detached() => {
                    driver.retire_detached(owner, dialog)?;
                }
                Driver::Queued(driver) if driver.detached() => driver.retire_detached()?,
                _ => {}
            }
        }
        self.legs.retain(|_, d| !d.done());
        Ok(())
    }
}

enum Signal<'a> {
    Control(&'a Voice),
    HangupWithResponse(&'a str),
    Tick,
    Packet(&'a str),
    Permit(bool),
    Complete(u64, Outcome),
    // Transport has already recorded a definitive refusal under its real key.
    RefusedPacket(u64),
}
enum Effect {
    Report(String),
    Failure(client::Failure, adapters::outgoing::Report),
    Plan(u64, cp::Plan),
    Packet(u64, bool, String),
    Handoff(u64, Box<multi::Handoff>),
    Idle(String),
    Refused(String),
    Failed(Error, bool),
    Inviting,
    Unannounced,
}
impl From<mo::Output> for Effect {
    fn from(value: mo::Output) -> Self {
        use mo::Output as O;
        match value {
            O::Plan { serial, plan } => Self::Plan(serial, plan),
            O::Packet {
                serial,
                answer,
                text,
            } => Self::Packet(serial, answer, text),
            O::Inviting => Self::Inviting,
            O::Report(r) => mo::worker_failure(r).map_or_else(
                || Self::Report(r.to_string()),
                |cause| Self::Failure(cause, r),
            ),
            O::Handoff { serial, value } => Self::Handoff(serial, value),
            O::Idle(text) => Self::Idle(text),
            O::Failed {
                error, uncertain, ..
            } => Self::Failed(error, uncertain),
        }
    }
}
impl From<mt::Output> for Effect {
    fn from(value: mt::Output) -> Self {
        use mt::Output as O;
        match value {
            O::Plan { serial, plan } => Self::Plan(serial, plan),
            O::Packet {
                serial,
                answer,
                text,
            } => Self::Packet(serial, answer, text),
            O::Unannounced => Self::Unannounced,
            O::Report(r) => Self::Report(r.to_string()),
            O::Handoff { serial, value } => Self::Handoff(serial, value),
            O::Idle(text) => Self::Idle(text),
            O::Failed {
                error, uncertain, ..
            } => Self::Failed(error, uncertain),
        }
    }
}
impl From<group::queued::Effect> for Effect {
    fn from(value: group::queued::Effect) -> Self {
        use group::queued::Effect as E;
        match value {
            E::Line(line) => Self::Report(line),
            E::Idle(packet) => Self::Idle(packet),
            E::Refused(invite) => Self::Refused(invite),
            E::Plan { serial, plan } => Self::Plan(serial, plan),
            E::Packet {
                serial,
                answer,
                text,
            } => Self::Packet(serial, answer, text),
            E::Failed {
                error, uncertain, ..
            } => Self::Failed(error, uncertain),
        }
    }
}
impl From<group::Output> for Effect {
    fn from(value: group::Output) -> Self {
        match value {
            group::Output::Line(line) => Self::Report(line),
            group::Output::Idle(packet) => Self::Idle(packet),
            group::Output::Failed {
                error, uncertain, ..
            } => Self::Failed(error, uncertain),
        }
    }
}
fn call_id(text: &str) -> Option<&str> {
    sip::headers_with_compact(text, "Call-ID")
        .next()
        .filter(|v| !v.is_empty())
}
impl Dispatcher {
    /// What an interrupted dispatcher still has to say to the other side of
    /// each call. The owner sends it once, if it still can.
    pub fn farewell(&mut self) -> Vec<String> {
        std::mem::take(&mut self.words)
    }
    pub(super) fn paired_dialog(&self, event: &Event, epoch: u64, text: &str) -> Option<u64> {
        let EventKind::Voice {
            dialog,
            action: Voice::Control(worker::wire::Control::Hangup),
        } = event.kind
        else {
            return None;
        };
        if event.binding != self.owner
            || self.exited
            || !self.online()
            || !self.engine_open
            || self.epoch() != Some(epoch)
            || text.len() > sip::MAX_HEADER.saturating_mul(2)
            || self.calls.active() != Some(dialog)
            || self
                .calls
                .held
                .get(&dialog)
                .is_some_and(|queue| !queue.is_empty())
        {
            return None;
        }
        let Driver::Mo(driver) = self.calls.legs.get(&dialog)? else {
            return None;
        };
        driver.pending_invite_response(text).then_some(dialog)
    }
    pub(super) fn paired_hangup(
        &mut self,
        dialog: u64,
        text: &str,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.advance(dialog, Signal::HangupWithResponse(text), ports, out)
    }
    fn overdue_failure(&mut self, out: &mut Vec<Output>) -> Result<bool, Error> {
        if self
            .calls
            .failing
            .as_ref()
            .is_none_or(|f| self.now < f.deadline)
        {
            return Ok(false);
        }
        // The worker has not confirmed withdrawal. Never invent an ended
        // line, release the registration locally or submit the fault twice.
        let key = self.ledger.key()?;
        self.ledger
            .fail(key, Source::Worker, Error::Timeout, true, out);
        Ok(true)
    }
    pub(super) fn voice(
        &mut self,
        dialog: u64,
        action: Voice,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if self.overdue_failure(out)? {
            return Ok(());
        }
        if self
            .calls
            .failing
            .as_ref()
            .is_some_and(|f| f.epoch == self.epoch && f.dialog == dialog)
            && matches!(action, Voice::SessionLost | Voice::Quit)
        {
            self.calls.failing = None;
            self.online = false;
            return Ok(());
        }
        if !matches!(action, Voice::Dial { .. } | Voice::Incoming { .. }) {
            return self.advance(dialog, Signal::Control(&action), ports, out);
        }
        if dialog <= self.calls.last || self.calls.active().is_some() || !self.online() {
            return Err(Error::Stale);
        }
        if self.calls.legs.len() >= MAX_WAITING {
            return Err(Error::TooMany);
        }
        self.calls.last = dialog;
        let mut queued = VecDeque::new();
        let incoming = matches!(action, Voice::Incoming { .. });
        let mut configured = false;
        let startup: Result<(Driver, Vec<Effect>), Error> = match action {
            Voice::Dial { number, multi } => ports
                .outgoing(self.owner, self.epoch, dialog, &number, multi)
                .and_then(|cfg| {
                    configured = true;
                    if cfg.multi != multi {
                        return Err(Error::Stale);
                    }
                    let version = ports.outgoing_sdp_version(self.owner, self.epoch, dialog);
                    mo::Driver::new_with_sdp_version(self.owner, dialog, self.now, cfg, version)
                })
                .map(|(d, o)| {
                    (
                        Driver::Mo(Box::new(d)),
                        o.into_iter().map(Effect::from).collect(),
                    )
                }),
            Voice::Incoming { multi } => {
                let pending = self.calls.pending.take().ok_or(Error::Stale)?;
                queued = pending.queue;
                let id = call_id(&pending.packet).ok_or(Error::Protocol)?.to_owned();
                ports
                    .incoming(self.owner, self.epoch, dialog, pending.packet, multi)
                    .and_then(|cfg| {
                        configured = true;
                        if cfg.incoming.owner != self.owner
                            || cfg.incoming.multi != multi
                            || call_id(&cfg.invite) != Some(id.as_str())
                        {
                            return Err(Error::Stale);
                        }
                        mt::Driver::with_placement(
                            self.owner,
                            dialog,
                            self.now,
                            cfg,
                            mt::AnswerPlacement::ReliableRinging,
                        )
                    })
                    .map(|(d, o)| {
                        (
                            Driver::Mt(Box::new(d)),
                            o.into_iter().map(Effect::from).collect(),
                        )
                    })
            }
            _ => return Err(Error::Protocol),
        };
        let (driver, outputs) = match startup {
            Ok(v) => v,
            Err(error) => {
                if configured {
                    ports.voice_setup_failed(self.owner, self.epoch, dialog);
                }
                let key = self.ledger.key()?;
                self.ledger
                    .fail(key, Source::Voice(dialog), error, false, out);
                let value = if incoming {
                    Feedback::Unannounced { dialog }
                } else {
                    Feedback::Voice {
                        dialog,
                        report: VoiceReport::Ended("failed:setup".into()),
                    }
                };
                self.feedback(value, out);
                return Ok(());
            }
        };
        if incoming {
            self.calls.unannounced = Some(dialog)
        }
        self.calls.version_owner = Some(dialog);
        self.calls.legs.insert(dialog, driver);
        self.effects(dialog, outputs, ports, out)?;
        for packet in queued {
            if self.uncertain().is_some() {
                break;
            }
            self.voice_packet(&packet, ports, out)?;
        }
        Ok(())
    }

    fn advance(
        &mut self,
        dialog: u64,
        signal: Signal<'_>,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let driver = self.calls.legs.get_mut(&dialog).ok_or(Error::Stale)?;
        let rejected = match signal {
            Signal::Control(Voice::BindingRemoved(loss)) => driver
                .identity()
                .is_some_and(|id| self.engines.rejected(Some(*loss), id)),
            _ => false,
        };
        let released = matches!(signal, Signal::Control(Voice::Quit | Voice::SessionLost));
        let over = matches!(
            signal,
            Signal::HangupWithResponse(_)
                | Signal::Control(Voice::Control(worker::wire::Control::Hangup))
        );
        let mut effects: Vec<Effect> = match driver {
            Driver::Mo(driver) => {
                let event = match signal {
                    Signal::HangupWithResponse(text) => mo::Input::HangupWithResponse(text),
                    Signal::Tick => mo::Input::Tick,
                    Signal::Control(action) => mo::Input::Control { action, rejected },
                    Signal::Permit(ok) => mo::Input::Permit(ok),
                    Signal::Complete(serial, outcome) => mo::Input::Complete { serial, outcome },
                    Signal::RefusedPacket(serial) => mo::Input::Complete {
                        serial,
                        outcome: Outcome::Rejected,
                    },
                    Signal::Packet(packet) => mo::Input::Packet(packet),
                };
                driver
                    .step(self.owner, dialog, self.now, event)?
                    .into_iter()
                    .filter(|action| {
                        !matches!((&signal, action),
                            (Signal::RefusedPacket(issued),
                             mo::Output::Failed { serial, error: Error::Rejected, uncertain: false })
                            if issued == serial)
                    })
                    .map(Effect::from)
                    .collect()
            }
            Driver::Mt(driver) => {
                let event = match signal {
                    Signal::Tick => mt::Input::Tick,
                    Signal::Control(action) => mt::Input::Control { action, rejected },
                    Signal::Complete(serial, outcome) => mt::Input::Complete { serial, outcome },
                    Signal::Packet(packet) => mt::Input::Packet(packet),
                    Signal::Permit(_)
                    | Signal::HangupWithResponse(_)
                    | Signal::RefusedPacket(_) => return Err(Error::Stale),
                };
                driver
                    .step(self.owner, dialog, self.now, event)?
                    .into_iter()
                    .map(Effect::from)
                    .collect()
            }
            Driver::Group(driver) => {
                let event = match signal {
                    Signal::Tick => group::Input::Tick,
                    Signal::Control(action) => group::Input::Control { action, rejected },
                    Signal::Packet(packet) => group::Input::Packet(packet),
                    _ => return Err(Error::Stale),
                };
                let io = ports
                    .group(self.owner, self.epoch, dialog)
                    .ok_or(Error::Unsupported)?;
                let actions = driver.step(self.owner, dialog, self.now, event, io)?;
                self.calls.last_leg = driver.serial();
                actions.into_iter().map(Effect::from).collect()
            }
            Driver::Queued(driver) => {
                use group::queued::Input;
                let event = match signal {
                    Signal::Tick => Input::Tick,
                    Signal::Control(Voice::Multi(command)) if command.starts_with("dial ") => {
                        Input::Dial(
                            ports
                                .group_outgoing(self.owner, self.epoch, dialog, &command[5..])
                                .ok()
                                // Refuse a useless number before any hold.
                                .filter(|c| c.normalized.is_some())
                                .map(Box::new),
                        )
                    }
                    Signal::Control(Voice::Multi(command)) if command.starts_with("join ") => {
                        Input::Join(
                            ports
                                .group_outgoing(self.owner, self.epoch, dialog, &command[5..])
                                .ok()
                                .filter(|c| c.normalized.is_some())
                                .map(Box::new),
                        )
                    }
                    Signal::Control(action) => Input::Control { action, rejected },
                    Signal::Packet(packet) => Input::Packet(packet),
                    Signal::Complete(serial, outcome) => Input::Complete { serial, outcome },
                    _ => return Err(Error::Stale),
                };
                let actions = driver.step(self.owner, dialog, self.now, event)?;
                self.calls.last_leg = driver.serial();
                actions.into_iter().map(Effect::from).collect()
            }
        };
        if released {
            // The worker has already removed its public dialog. The group
            // still has to release media, but its final lines are duplicates.
            effects.retain(|e| {
                !matches!(
                    e,
                    Effect::Report(_) | Effect::Failure(..) | Effect::Unannounced
                )
            });
        }
        if over || released {
            self.hurry();
        }
        self.effects(dialog, effects, ports, out)
    }

    fn effects(
        &mut self,
        dialog: u64,
        effects: Vec<Effect>,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        for effect in effects {
            if self.uncertain().is_some() {
                break;
            }
            match effect {
                Effect::Failure(cause, report) => {
                    if self.calls.version_owner != Some(dialog) || self.epoch == 0 {
                        return Err(Error::Stale);
                    }
                    if self.online() {
                        self.calls.failing = Some(PendingFailure {
                            epoch: self.epoch,
                            dialog,
                            deadline: self.now.saturating_add(IO_TIMEOUT),
                        });
                        self.feedback(
                            Feedback::Failure {
                                epoch: self.epoch,
                                dialog,
                                cause,
                            },
                            out,
                        );
                    } else {
                        // A prior binding loss already took the registration.
                        // Finish its still-owned call without a second loss.
                        self.feedback(
                            Feedback::Voice {
                                dialog,
                                report: VoiceReport::parse(&report.to_string())?,
                            },
                            out,
                        );
                    }
                }
                Effect::Report(line) => {
                    let report = VoiceReport::parse(&line)?;
                    if self.calls.unannounced == Some(dialog)
                        && matches!(report, VoiceReport::Ended(_))
                    {
                        self.calls.unannounced = None;
                        self.feedback(Feedback::Unannounced { dialog }, out)
                    } else {
                        if matches!(report, VoiceReport::Incoming(_)) {
                            self.calls.unannounced = None;
                        }
                        self.feedback(Feedback::Voice { dialog, report }, out)
                    }
                }
                Effect::Plan(serial, plan) => {
                    let report = plan.describes_state();
                    let ahead = plan.shows_call();
                    let job = ControlJob::Voice {
                        dialog,
                        serial,
                        report,
                        ahead,
                        open: true,
                    };
                    self.enqueue(job, plan, out, ports)?
                }
                Effect::Packet(serial, answer, text) => {
                    self.packet_send(Some((dialog, serial)), answer, text, out)?
                }
                Effect::Idle(_) if dialog <= self.calls.closed_through => {
                    // This request was queued on a retired path. Processing it
                    // now would send on epoch zero or authorize a successor's
                    // path. Report the local refusal and finish CP cleanup.
                    let key = self.ledger.key()?;
                    self.ledger
                        .fail(key, Source::Idle, Error::Stale, false, out);
                }
                Effect::Idle(text) => self.idle(&text, out)?,
                Effect::Refused(invite) => self.caller_refused(&invite, out),
                Effect::Handoff(serial, h) => self.handoff(dialog, serial, *h, ports, out)?,
                Effect::Inviting => {
                    if self.calls.permit.is_some() {
                        return Err(Error::InProgress);
                    }
                    self.calls.permit = Some((dialog, self.now.saturating_add(IO_TIMEOUT)));
                    self.feedback(Feedback::Inviting { dialog }, out)
                }
                Effect::Unannounced => self.feedback(Feedback::Unannounced { dialog }, out),
                Effect::Failed(error, uncertain) => {
                    let key = self.ledger.key()?;
                    self.ledger
                        .fail(key, Source::Voice(dialog), error, uncertain, out);
                }
            }
        }
        if self
            .calls
            .legs
            .get(&dialog)
            .is_some_and(|d| d.deferred() || d.done())
        {
            self.release_sdp_version(dialog, out);
        }
        if self.uncertain().is_none() {
            self.peer_hold(dialog, out);
        }
        if self.calls.legs.get(&dialog).is_some_and(Driver::done) {
            self.calls.legs.remove(&dialog);
            self.calls.held.remove(&dialog);
            if self.calls.unannounced == Some(dialog) {
                self.calls.unannounced = None;
            }
            if self.calls.permit.is_some_and(|(id, _)| id == dialog) {
                self.calls.permit = None;
            }
        }
        Ok(())
    }
    /// Report each change once. The end of the call needs no return.
    fn peer_hold(&mut self, dialog: u64, out: &mut Vec<Output>) {
        let Some(leg) = self.calls.legs.get(&dialog) else {
            return;
        };
        let holds = leg.peer_holds();
        if leg.done() || holds == (self.calls.held_by_peer == Some(dialog)) {
            return;
        }
        self.calls.held_by_peer = holds.then_some(dialog);
        out.push(Output::Publish(Event {
            binding: self.owner,
            serial: None,
            kind: EventKind::PeerHold(holds),
        }));
    }
    fn release_sdp_version(&mut self, dialog: u64, out: &mut Vec<Output>) {
        if self.calls.version_owner != Some(dialog) {
            return;
        }
        let version = match self.calls.legs.get(&dialog) {
            Some(Driver::Mo(d)) => d.next_sdp_version(),
            Some(Driver::Mt(d)) => d.next_sdp_version(),
            _ => return,
        };
        self.calls.version_owner = None;
        out.push(Output::SdpVersion {
            binding: self.owner,
            dialog,
            version,
        });
    }
    fn handoff(
        &mut self,
        dialog: u64,
        serial: u64,
        h: multi::Handoff,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let last = self.calls.last_leg;
        match ports.group_queued(self.owner, self.epoch, dialog, last) {
            Err(Error::Unsupported) => {}
            queued => return self.queued_handoff(dialog, serial, queued, h, ports, out),
        }
        let attempt = ports
            .group_config(self.owner, self.epoch, dialog, last)
            .and_then(|cfg| {
                if cfg.last_serial != last {
                    return Err(Error::Stale);
                }
                let io = ports
                    .group(self.owner, self.epoch, dialog)
                    .ok_or(Error::Unsupported)?;
                group::Driver::new(self.owner, dialog, self.now, cfg, h, io)
            });
        let (driver, events) = match attempt {
            Ok(v) => v,
            Err(error) => {
                let key = self.ledger.key()?;
                self.ledger
                    .fail(key, Source::Voice(dialog), error, false, out);
                return self.advance(
                    dialog,
                    Signal::Complete(serial, Outcome::Rejected),
                    ports,
                    out,
                );
            }
        };
        let ambiguous = events.iter().any(|e| {
            matches!(
                e,
                group::Output::Failed {
                    uncertain: true,
                    ..
                }
            )
        });
        if ambiguous {
            let key = self.ledger.key()?;
            self.ledger
                .fail(key, Source::Voice(dialog), Error::Aborted, true, out);
            return Ok(());
        }
        let accepted = !events
            .iter()
            .any(|e| matches!(e, group::Output::Failed { .. }));
        self.advance(
            dialog,
            Signal::Complete(
                serial,
                if accepted {
                    Outcome::Confirmed
                } else {
                    Outcome::Rejected
                },
            ),
            ports,
            out,
        )?;
        if accepted {
            self.release_sdp_version(dialog, out);
            self.calls.last_leg = driver.serial();
            self.calls
                .legs
                .insert(dialog, Driver::Group(Box::new(driver)));
        }
        self.effects(
            dialog,
            events.into_iter().map(Effect::from).collect(),
            ports,
            out,
        )
    }

    fn queued_handoff(
        &mut self,
        dialog: u64,
        serial: u64,
        config: Result<group::queued::Config, Error>,
        call: multi::Handoff,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let last = self.calls.last_leg;
        let started = config.and_then(|cfg| {
            if cfg.last_serial != last {
                return Err(Error::Stale);
            }
            group::Queued::new(self.owner, dialog, self.now, cfg, call)
        });
        let (driver, effects) = match started {
            Ok(v) => v,
            Err(error) => {
                let key = self.ledger.key()?;
                self.ledger
                    .fail(key, Source::Voice(dialog), error, false, out);
                let refused = Signal::Complete(serial, Outcome::Rejected);
                return self.advance(dialog, refused, ports, out);
            }
        };
        let accepted = Signal::Complete(serial, Outcome::Confirmed);
        self.advance(dialog, accepted, ports, out)?;
        self.release_sdp_version(dialog, out);
        self.calls.last_leg = driver.serial();
        self.calls
            .legs
            .insert(dialog, Driver::Queued(Box::new(driver)));
        let effects = effects.into_iter().map(Effect::from).collect();
        self.effects(dialog, effects, ports, out)
    }

    pub(super) fn permit(
        &mut self,
        dialog: u64,
        approved: bool,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let (_, until) = self
            .calls
            .permit
            .filter(|(d, _)| *d == dialog)
            .ok_or(Error::Stale)?;
        self.calls.permit = None;
        self.advance(
            dialog,
            Signal::Permit(approved && self.now < until && self.online()),
            ports,
            out,
        )?;
        self.flush_held(dialog, ports, out)
    }
    pub(super) fn refused_packet(
        &mut self,
        dialog: u64,
        serial: u64,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if matches!(self.calls.legs.get(&dialog), Some(Driver::Mo(_))) {
            self.advance(dialog, Signal::RefusedPacket(serial), ports, out)?;
            self.flush_held(dialog, ports, out)
        } else {
            self.voice_complete(dialog, serial, Outcome::Rejected, ports, out)
        }
    }

    pub(super) fn voice_complete(
        &mut self,
        dialog: u64,
        serial: u64,
        outcome: Outcome,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.advance(dialog, Signal::Complete(serial, outcome), ports, out)?;
        self.flush_held(dialog, ports, out)
    }
    fn flush_held(
        &mut self,
        dialog: u64,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        while self.uncertain().is_none()
            && self.calls.legs.get(&dialog).is_some_and(|d| !d.blocked())
        {
            let Some(text) = self
                .calls
                .held
                .get_mut(&dialog)
                .and_then(VecDeque::pop_front)
            else {
                break;
            };
            self.advance(dialog, Signal::Packet(&text), ports, out)?;
        }
        Ok(())
    }

    pub(super) fn voice_packet(
        &mut self,
        text: &str,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if let Some(pending) = self.calls.pending.as_mut() {
            if call_id(&pending.packet).is_some_and(|id| Some(id) == call_id(text)) {
                if pending.queue.len() >= MAX_WAITING {
                    return Err(Error::TooMany);
                }
                pending.queue.push_back(text.into());
                return Ok(());
            }
        }
        let late = call_id(text).and_then(|id| {
            self.calls.legs.iter().find_map(|(n, d)| {
                match d {
                    Driver::Mo(leg) => leg.detached() && leg.call_id() == Some(id),
                    Driver::Queued(group) => group.detached() && group.owns_late(id),
                    _ => false,
                }
                .then_some(*n)
            })
        });
        let Some(dialog) = late.or_else(|| self.calls.active()) else {
            return self.idle(text, out);
        };
        if self.calls.legs.get(&dialog).is_some_and(Driver::blocked) {
            // An unrelated initial INVITE has its own transaction. Keeping
            // it behind the MO's pending final ACK would discard the caller
            // when the old driver and its held responses are retired.
            if text.starts_with("INVITE ") {
                let mut vias = Vec::new();
                let invite = adapters::packet::request(text, &mut vias, None)?;
                if invite.to_tag.is_empty()
                    && matches!(self.calls.legs.get(&dialog), Some(Driver::Mo(leg))
                        if !leg.detached() && leg.call_id() != Some(invite.call_id))
                {
                    return self.idle(text, out);
                }
            }
            let queued = self.calls.held.entry(dialog).or_default();
            if queued.len() >= MAX_WAITING {
                return Err(Error::TooMany);
            }
            queued.push_back(text.into());
            return Ok(());
        }
        // The answered or ringing call would refuse a new caller by itself,
        // and nobody would learn of the attempt.
        if text.starts_with("INVITE ") {
            let mut vias = Vec::new();
            let other = matches!(self.calls.legs.get(&dialog), Some(Driver::Mt(leg))
            if adapters::packet::request(text, &mut vias, None).is_ok_and(|r| {
                r.to_tag.is_empty() && leg.refuses(r.call_id)
            }));
            if other {
                return self.idle(text, out);
            }
        }
        self.advance(dialog, Signal::Packet(text), ports, out)
    }
    fn idle(&mut self, text: &str, out: &mut Vec<Output>) -> Result<(), Error> {
        let busy = self.calls.active().is_some() || self.calls.pending.is_some();
        match idle(text, !self.online() || self.loss.is_some(), busy)? {
            Dispatch::Incoming => {
                if call_id(text).is_none() {
                    return Err(Error::Protocol);
                }
                self.calls.pending = Some(PendingInvite {
                    packet: text.into(),
                    deadline: self.now.saturating_add(IO_TIMEOUT),
                    queue: VecDeque::new(),
                });
                let callback = adapters::sip::headers(text, "Priority")
                    .any(|v| v.trim().eq_ignore_ascii_case("psap-callback"));
                if callback {
                    out.push(Output::Publish(Event {
                        binding: self.owner,
                        serial: None,
                        kind: EventKind::EmergencyCallback,
                    }));
                }
                self.feedback(Feedback::Incoming { epoch: self.epoch }, out);
            }
            Dispatch::Ignore => {}
            Dispatch::Reply(packet) => {
                self.packet_send(None, true, packet, out)?;
                if busy && self.online() && self.loss.is_none() && text.starts_with("INVITE ") {
                    self.caller_refused(text, out);
                }
            }
        }
        Ok(())
    }
    /// The service has no other way to learn about a caller answered here.
    /// Only a new call counts, never a request inside an existing dialog.
    fn caller_refused(&mut self, invite: &str, out: &mut Vec<Output>) {
        let mut vias = Vec::new();
        let Ok(request) = adapters::packet::request(invite, &mut vias, None) else {
            return;
        };
        let known = &mut self.calls.refused;
        if !request.to_tag.is_empty() || known.iter().any(|id| id == request.call_id) {
            return;
        }
        if known.len() == MAX_WAITING {
            known.pop_front();
        }
        known.push_back(request.call_id.to_owned());
        let number = multi::caller(invite);
        out.push(Output::Publish(Event {
            binding: self.owner,
            serial: None,
            kind: EventKind::CallerRefused((!number.is_empty()).then(|| number.to_owned())),
        }));
    }
    pub(super) fn decline_incoming(
        &mut self,
        epoch: u64,
        code: u16,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if self.epoch() != Some(epoch) || !matches!(code, 480 | 486) {
            return Err(Error::Stale);
        }
        let pending = self.calls.pending.take().ok_or(Error::Stale)?;
        let Dispatch::Reply(packet) = idle(&pending.packet, code == 480, code == 486)? else {
            return Err(Error::Protocol);
        };
        self.packet_send(None, true, packet, out)?;
        if code == 486 {
            self.caller_refused(&pending.packet, out);
        }
        Ok(())
    }
    pub(super) fn voice_tick(
        &mut self,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if self.overdue_failure(out)? {
            return Ok(());
        }
        if self
            .calls
            .pending
            .as_ref()
            .is_some_and(|p| p.deadline <= self.now)
        {
            let key = self.ledger.key()?;
            self.ledger
                .fail(key, Source::Worker, Error::Timeout, true, out);
            return Ok(());
        }
        if let Some((id, _)) = self.calls.permit.filter(|(_, t)| *t <= self.now) {
            self.permit(id, false, ports, out)?;
        }
        let due: Vec<_> = self
            .calls
            .legs
            .iter()
            .filter_map(|(id, d)| d.deadline().is_some_and(|t| t <= self.now).then_some(*id))
            .collect();
        for dialog in due {
            if self.uncertain().is_some() {
                break;
            }
            self.advance(dialog, Signal::Tick, ports, out)?;
        }
        Ok(())
    }
}
