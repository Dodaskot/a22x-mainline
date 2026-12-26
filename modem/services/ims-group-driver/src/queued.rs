//! The call group of an owner that queues every effect.
//!
//! The control-plan owner answers a plan long after it was submitted, so the
//! synchronous [super::PlanControl] cannot serve it. This driver hands out one
//! plan at a time, keeps the group still until the result arrives and only
//! then lets the next call have the audio. It also runs the INVITE of a second
//! outgoing call with the ordinary outgoing driver.
//!
//! "multi done" leaves only after the last plan and packet were answered. By
//! then the channel is free. SIP retransmissions replace a refused packet.
use super::{cp, multi, voice, Binding, Error, Loss, Voice};
use a22x_ims_adapters::{
    outgoing::{End, Fallback, Report},
    sip, worker,
};
pub use a22x_ims_mo_driver as mo;
use a22x_ims_mo_driver::Outcome;
use multi::{Acquired, Delivery, DialEvent, Media};
use std::collections::{BTreeMap, VecDeque};
use std::net::Ipv6Addr;
use std::sync::Arc;
use worker::wire::Control as Word;

const MAX_HELD: usize = 32;

pub struct Config {
    pub path: multi::Config,
    /// Where the proxy sends responses to this side's own requests.
    pub server_port: u16,
    pub last_serial: u64,
    pub profile: Arc<cp::Profile>,
    /// Fresh entropy at each call, as for the outgoing engine.
    pub fresh: fn() -> u64,
}

pub enum Input<'a> {
    Tick,
    /// Hold packets while [Queued::blocked].
    Packet(&'a str),
    Control {
        action: &'a Voice,
        rejected: bool,
    },
    /// "multi dial NUMBER" with the owner's configuration of the new call.
    /// None refuses the command, for example without a usable registration.
    Dial(Option<Box<mo::Config>>),
    /// "multi join ADDRESS" with the configuration of the call to the server.
    Join(Option<Box<mo::Config>>),
    Complete {
        serial: u64,
        outcome: Outcome,
    },
}

/// Every Plan and Packet needs exactly one Complete with the same serial.
pub enum Effect {
    Line(String),
    Idle(String),
    /// The INVITE of a caller who got 486 and never became a call.
    Refused(String),
    Plan {
        serial: u64,
        plan: cp::Plan,
    },
    Packet {
        serial: u64,
        answer: bool,
        text: String,
    },
    Failed {
        serial: u64,
        error: Error,
        uncertain: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Acquire { last: bool },
    Stop,
    Clear,
    Call { id: u64, serial: u64 },
}

/// The effects of one turn of the group, in their order.
struct Port {
    jobs: VecDeque<(Job, cp::Plan)>,
    out: Vec<Raw>,
    profile: Arc<cp::Profile>,
    local: Ipv6Addr,
    fresh: fn() -> u64,
    loss: Loss,
    primary: Option<String>,
    /// The channel is up, or its start was at least handed out.
    owned: bool,
    /// A stop was refused. Nothing may start on this channel again.
    broken: bool,
    finished: bool,
}

enum Raw {
    Line(String),
    Idle(String),
    Refused(String),
    Packet(bool, String),
}

impl Port {
    fn packet(&mut self, answer: bool, text: &str) -> Delivery {
        self.out.push(Raw::Packet(answer, text.to_owned()));
        Delivery::Sent
    }
}

impl multi::Control for Port {
    fn random(&mut self) -> u64 {
        (self.fresh)()
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        voice::answer_sdp(me, id, offer)
    }
    fn answer_update(
        &mut self,
        me: Ipv6Addr,
        origin: (u64, u64),
        offer: &str,
        current: &str,
    ) -> Result<String, Error> {
        voice::answer_update(me, origin, offer, current)
    }
    fn send(&mut self, packet: &str) -> Delivery {
        self.packet(false, packet)
    }
    fn answer(&mut self, packet: &str) -> Delivery {
        self.packet(true, packet)
    }
    fn replay(&mut self, packet: &str) -> Delivery {
        self.packet(true, packet)
    }
    fn acquire(&mut self, _: Media<'_>) -> bool {
        false
    }
    fn acquire_media(&mut self, media: Media<'_>) -> Acquired {
        if self.owned || self.broken {
            return Acquired::Refused;
        }
        // Validate the entire sequence before the first plan leaves.
        let start = cp::media_start(
            &self.profile,
            self.local,
            (media.remote, media.port),
            Some(media.body),
            media.incoming,
            true,
        );
        let list = cp::call_list(media.number, Some(1), media.incoming);
        let (Ok(start), Ok(list)) = (start, list) else {
            return Acquired::Refused;
        };
        self.owned = true;
        self.jobs.extend([
            (
                Job::Acquire { last: false },
                cp::incoming_prepare(&self.profile, self.local, true),
            ),
            (Job::Acquire { last: false }, start),
            (Job::Acquire { last: true }, list),
        ]);
        Acquired::Pending
    }
    fn release(&mut self) -> bool {
        if !self.owned || self.broken {
            return true;
        }
        self.owned = false;
        let waiting = |job: &Job| matches!(job, Job::Acquire { .. });
        let unsent = self.jobs.iter().filter(|(job, _)| waiting(job)).count();
        self.jobs.retain(|(job, _)| !waiting(job));
        // Nothing of an entirely unsent start reached the channel.
        if unsent < 3 {
            self.jobs
                .push_back((Job::Stop, cp::media_stop(&self.profile, true)));
        }
        true
    }
    fn clear_call_list(&mut self) {
        if !self.broken {
            if let Ok(plan) = cp::call_list("", None, false) {
                self.jobs.push_back((Job::Clear, plan));
            }
        }
    }
    fn line(&mut self, line: &str) {
        if line == "multi done" {
            self.finished = true;
        } else {
            self.out.push(Raw::Line(line.to_owned()));
        }
    }
    fn idle_request(&mut self, packet: &str) {
        self.out.push(Raw::Idle(packet.to_owned()));
    }
    fn caller_refused(&mut self, invite: &str) {
        self.out.push(Raw::Refused(invite.to_owned()));
    }
    fn binding_loss(&self) -> bool {
        self.loss.removed
    }
    fn dialog_rejected(&self, identity: &str) -> bool {
        self.loss.rejected && self.primary.as_deref() == Some(identity)
    }
    /// The reader delivers a CANCEL as the next packet by itself.
    fn queued_cancel(&mut self, _: &str) -> Option<String> {
        None
    }
}

/// One outgoing call of this group, from its reservation to the handoff. A
/// locally cancelled one stays for the late answer of the network.
struct Call {
    id: u64,
    driver: Box<mo::Driver>,
    held: VecDeque<String>,
}

#[derive(Clone, Copy)]
enum Sender {
    Group,
    Call { id: u64, serial: u64 },
}

enum Held {
    Packet(String),
    Command(String),
    Hangup,
    Dial(Option<Box<mo::Config>>),
    Join(Option<Box<mo::Config>>),
    Check,
}

pub struct Queued {
    owner: Binding,
    dialog: u64,
    now: u64,
    group: multi::State,
    port: Port,
    primary_serial: u64,
    serial: u64,
    flight: Option<(u64, Job)>,
    packets: BTreeMap<u64, Sender>,
    held: VecDeque<Held>,
    prepared: Option<Box<mo::Config>>,
    call: Option<Call>,
    late: Vec<Call>,
    /// The worker removed this dialog: quit, or the loss of its session.
    gone: Option<Voice>,
    ended: bool,
}

impl Queued {
    /// An Err is a clean refusal: the single call keeps its dialog and audio.
    pub fn new(
        owner: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        first: multi::Handoff,
    ) -> Result<(Self, Vec<Effect>), Error> {
        if owner.generation == 0 || dialog == 0 {
            return Err(Error::Stale);
        }
        let primary_serial = config.last_serial.checked_add(1).ok_or(Error::TooMany)?;
        let identity = match &first {
            multi::Handoff::Incoming { local_identity, .. }
            | multi::Handoff::Outgoing { local_identity, .. } => local_identity,
        };
        let mut port = Port {
            jobs: VecDeque::new(),
            out: Vec::new(),
            profile: config.profile,
            local: config.path.me,
            fresh: config.fresh,
            loss: Loss::default(),
            primary: (!identity.is_empty()).then(|| identity.clone()),
            owned: true,
            broken: false,
            finished: false,
        };
        let mut group = multi::State::new(owner, config.path, config.last_serial)?;
        group.protected_server(config.server_port)?;
        group.start(owner, now_ns, first, &mut port)?;
        let mut driver = Self {
            owner,
            dialog,
            now: now_ns,
            group,
            port,
            primary_serial,
            serial: 0,
            flight: None,
            packets: BTreeMap::new(),
            held: VecDeque::new(),
            prepared: None,
            call: None,
            late: Vec::new(),
            gone: None,
            ended: false,
        };
        let mut out = Vec::new();
        driver.settle(&mut out)?;
        Ok((driver, out))
    }

    /// See [multi::State::return_after_remote].
    pub fn return_after_remote(&mut self, automatic: bool) {
        self.group.return_after_remote(automatic);
    }

    pub fn serial(&self) -> u64 {
        self.group.serial()
    }

    pub fn local_identity(&self) -> Option<&str> {
        self.port.primary.as_deref()
    }

    /// A plan is out. The next one may depend on its result.
    pub fn blocked(&self) -> bool {
        self.flight.is_some() || !self.port.jobs.is_empty()
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.blocked() {
            return None;
        }
        self.group
            .deadline_ns()
            .into_iter()
            .chain(
                self.call
                    .iter()
                    .chain(&self.late)
                    .filter_map(|c| c.driver.deadline_ns()),
            )
            .min()
    }

    /// The group reported its end. Only cancelled calls still wait for the
    /// last answer of the network, which must not block a new dialog.
    pub fn detached(&self) -> bool {
        self.ended && !self.late.is_empty()
    }

    pub fn done(&self) -> bool {
        self.ended && self.late.is_empty()
    }

    /// Whether a detached call of this group owns the Call-ID.
    pub fn owns_late(&self, call_id: &str) -> bool {
        self.late
            .iter()
            .any(|c| c.driver.call_id() == Some(call_id))
    }

    /// The registration is closed. Keep only receipts and local cleanup.
    pub fn retire_detached(&mut self) -> Result<(), Error> {
        for call in &mut self.late {
            call.held.clear();
            if call.driver.detached() {
                call.driver.retire_detached(self.owner, call.id)?;
            }
        }
        self.late.retain(|c| !c.driver.done());
        Ok(())
    }

    pub fn step(
        &mut self,
        owner: Binding,
        dialog: u64,
        now_ns: u64,
        input: Input<'_>,
    ) -> Result<Vec<Effect>, Error> {
        if owner != self.owner || dialog != self.dialog || now_ns < self.now || self.done() {
            return Err(Error::Stale);
        }
        if matches!(input, Input::Packet(_)) && self.blocked() {
            return Err(Error::InProgress);
        }
        self.now = now_ns;
        let mut out = Vec::new();
        match input {
            Input::Complete { serial, outcome } => self.complete(serial, outcome, &mut out)?,
            Input::Tick => self.tick(&mut out)?,
            Input::Packet(text) => {
                self.tick(&mut out)?;
                if self.blocked() {
                    // An expired timer needs the channel first.
                    self.hold(Held::Packet(text.to_owned()))?;
                } else {
                    self.packet(text, &mut out)?;
                }
            }
            Input::Dial(config) => self.hold(Held::Dial(config))?,
            Input::Join(config) => self.hold(Held::Join(config))?,
            Input::Control { action, rejected } => self.control(action, rejected, &mut out)?,
        }
        self.settle(&mut out)?;
        Ok(out)
    }

    fn hold(&mut self, item: Held) -> Result<(), Error> {
        if self.held.len() >= MAX_HELD {
            return Err(Error::TooMany);
        }
        self.held.push_back(item);
        Ok(())
    }

    fn control(
        &mut self,
        action: &Voice,
        rejected: bool,
        out: &mut Vec<Effect>,
    ) -> Result<(), Error> {
        match action {
            Voice::Multi(command) => self.hold(Held::Command(command.clone())),
            Voice::Control(Word::Hangup) => self.hold(Held::Hangup),
            Voice::BindingRemoved(reason) => {
                self.port.loss.removed = true;
                if *reason == worker::registration::Loss::Rejected && rejected {
                    self.port.loss.rejected = true;
                    self.call_step(None, mo::Input::Control { action, rejected }, out)?;
                }
                self.hold(Held::Check)
            }
            Voice::Quit | Voice::SessionLost => {
                // The worker already removed its dialog. Later lines would
                // belong to nobody.
                self.gone = Some(if matches!(action, Voice::Quit) {
                    Voice::Quit
                } else {
                    Voice::SessionLost
                });
                self.held.clear();
                let (owner, now) = (self.owner, self.now);
                let result = if matches!(action, Voice::Quit) {
                    self.group.stop(owner, now, &mut self.port)
                } else {
                    self.group.session_lost(owner, now, &mut self.port)
                };
                self.group_result(result, out);
                Ok(())
            }
            _ => Err(Error::WrongState),
        }
    }

    /// The last words of a service which can not finish these calls, see
    /// [mo::Driver::farewell].
    pub fn farewell(&mut self) -> Vec<String> {
        let mut words = Vec::new();
        for call in self.call.iter_mut().chain(&mut self.late) {
            words.extend(call.driver.farewell());
        }
        self.port.out.clear();
        let _ = self.group.stop(self.owner, self.now, &mut self.port);
        words.extend(self.port.out.drain(..).filter_map(|item| match item {
            Raw::Packet(_, text) => Some(text),
            _ => None,
        }));
        self.port.jobs.clear();
        words
    }

    fn tick(&mut self, out: &mut Vec<Effect>) -> Result<(), Error> {
        if self.blocked() {
            return Ok(());
        }
        if self.group.deadline_ns().is_some_and(|due| due <= self.now) {
            let result = self.group.tick(self.owner, self.now, &mut self.port);
            self.group_result(result, out);
        }
        let due: Vec<u64> = self
            .call
            .iter()
            .chain(&self.late)
            .filter(|c| c.driver.deadline_ns().is_some_and(|at| at <= self.now))
            .map(|c| c.id)
            .collect();
        for id in due {
            self.call_step(Some(id), mo::Input::Tick, out)?;
        }
        Ok(())
    }

    fn packet(&mut self, text: &str, out: &mut Vec<Effect>) -> Result<(), Error> {
        let id = sip::headers_with_compact(text, "Call-ID").next();
        let target = self
            .call
            .iter_mut()
            .chain(&mut self.late)
            .find(|c| id.is_some() && c.driver.call_id() == id);
        if let Some(call) = target {
            if call.driver.pending().is_some() || call.driver.awaiting_permit() {
                if call.held.len() >= MAX_HELD {
                    return Err(Error::TooMany);
                }
                call.held.push_back(text.to_owned());
                return Ok(());
            }
            let id = call.id;
            return self.call_step(Some(id), mo::Input::Packet(text), out);
        }
        if self.group.active() {
            let result = self
                .group
                .inbound(self.owner, self.now, text, &mut self.port);
            self.group_result(result, out);
        } else {
            out.push(Effect::Idle(text.to_owned()));
        }
        Ok(())
    }

    fn complete(
        &mut self,
        serial: u64,
        outcome: Outcome,
        out: &mut Vec<Effect>,
    ) -> Result<(), Error> {
        if outcome == Outcome::Unknown {
            return Err(Error::Aborted);
        }
        if let Some(sender) = self.packets.remove(&serial) {
            // A refused packet of the group is a lost datagram: its timers and
            // the peer's repeated request recover it.
            if let Sender::Call { id, serial } = sender {
                self.call_step(Some(id), mo::Input::Complete { serial, outcome }, out)?;
            }
            return Ok(());
        }
        let (_, job) = self
            .flight
            .take_if(|(number, _)| *number == serial)
            .ok_or(Error::Stale)?;
        let ok = outcome == Outcome::Confirmed;
        match job {
            Job::Acquire { last } => {
                if !ok {
                    self.port
                        .jobs
                        .retain(|(job, _)| !matches!(job, Job::Acquire { .. }));
                }
                // A stop can have abandoned this start already. Its channel
                // release then follows in the queue.
                if self.port.owned && (last || !ok) {
                    let result = self
                        .group
                        .media_result(self.owner, self.now, ok, &mut self.port);
                    self.group_result(result, out);
                }
            }
            Job::Stop if !ok => {
                self.port.broken = true;
                self.port.owned = false;
                self.port
                    .jobs
                    .retain(|(job, _)| matches!(job, Job::Call { .. }));
                out.push(Effect::Failed {
                    serial,
                    error: Error::Rejected,
                    uncertain: false,
                });
                if self.group.active() {
                    let result = self.group.media_lost(self.owner, self.now, &mut self.port);
                    self.group_result(result, out);
                }
            }
            Job::Clear if !ok => out.push(Effect::Failed {
                serial,
                error: Error::Rejected,
                uncertain: false,
            }),
            Job::Stop | Job::Clear => {}
            Job::Call { id, serial } => {
                self.call_step(Some(id), mo::Input::Complete { serial, outcome }, out)?;
            }
        }
        Ok(())
    }

    /// Move the effects of the group behind those already in this step. Its
    /// own errors ended the calls and were reported by their final lines.
    fn group_result(&mut self, _: Result<(), Error>, out: &mut Vec<Effect>) {
        for item in std::mem::take(&mut self.port.out) {
            match item {
                Raw::Line(line) => {
                    if self.primary_ended(&line) {
                        self.port.primary = None;
                    }
                    if self.gone.is_none() {
                        self.tell(line, out);
                    }
                }
                Raw::Idle(text) => out.push(Effect::Idle(text)),
                Raw::Refused(text) => out.push(Effect::Refused(text)),
                Raw::Packet(answer, text) => {
                    let serial = self.next();
                    self.packets.insert(serial, Sender::Group);
                    out.push(Effect::Packet {
                        serial,
                        answer,
                        text,
                    });
                }
            }
        }
    }

    /// Hold and return of a conference happen in the dialog with its server.
    /// For the owner they happen to every member.
    fn tell(&self, line: String, out: &mut Vec<Effect>) {
        let state = line
            .strip_prefix("multi 3-")
            .and_then(|rest| rest.split_once(' '))
            .map(|(_, state)| state)
            .filter(|s| ["held", "active", "failed"].contains(&s.split(' ').next().unwrap_or("")));
        let members: Vec<_> = self.group.member_names().collect();
        match state {
            Some(state) if !members.is_empty() => {
                let each = |key: String| Effect::Line(format!("multi {key} {state}"));
                out.extend(members.into_iter().map(each));
            }
            _ => out.push(Effect::Line(line)),
        }
    }

    fn primary_ended(&self, line: &str) -> bool {
        line.strip_prefix("multi 1-")
            .and_then(|v| v.split_once(' '))
            .is_some_and(|(serial, state)| {
                serial.parse() == Ok(self.primary_serial) && state.starts_with("ended ")
            })
    }

    fn next(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    /// Run everything that waited for the channel, then release the next plan
    /// or report the end.
    fn settle(&mut self, out: &mut Vec<Effect>) -> Result<(), Error> {
        loop {
            self.group_result(Ok(()), out);
            if self.flight.is_none() {
                if let Some((job, plan)) = self.port.jobs.pop_front() {
                    let serial = self.next();
                    self.flight = Some((serial, job));
                    out.push(Effect::Plan { serial, plan });
                }
            }
            if self.blocked() {
                return Ok(());
            }
            if !self.group.active() && self.call.is_some() {
                // The group ended without its new call. Release that too.
                let stop = match self.gone {
                    Some(Voice::SessionLost) => Voice::SessionLost,
                    _ => Voice::Quit,
                };
                let input = mo::Input::Control {
                    action: &stop,
                    rejected: false,
                };
                self.call_step(None, input, out)?;
                if self.call.is_some() && !self.blocked() {
                    break;
                }
                continue;
            }
            if self.group.take_dial_cancel() {
                let hangup = Voice::Control(Word::Hangup);
                let input = mo::Input::Control {
                    action: &hangup,
                    rejected: false,
                };
                self.call_step(None, input, out)?;
                continue;
            }
            if self.call.is_none() && self.group.take_dial() {
                self.place(out)?;
                continue;
            }
            let Some(item) = self.held.pop_front() else {
                break;
            };
            self.apply(item, out)?;
        }
        let waits = |s: &Sender| match s {
            Sender::Group => true,
            Sender::Call { id, .. } => !self.late.iter().any(|c| c.id == *id),
        };
        if self.port.finished
            && !self.ended
            && self.call.is_none()
            && !self.packets.values().any(waits)
        {
            self.ended = true;
            if self.gone.is_none() {
                out.push(Effect::Line("multi done".into()));
            }
        }
        Ok(())
    }

    fn apply(&mut self, item: Held, out: &mut Vec<Effect>) -> Result<(), Error> {
        if !self.group.active() {
            return match item {
                Held::Packet(text) => self.packet(&text, out),
                _ => Ok(()),
            };
        }
        let (owner, now) = (self.owner, self.now);
        // A timer that expired while the plan was out comes first, and may
        // need the channel itself. The item then waits once more.
        if self.group.deadline_ns().is_some_and(|due| due <= now) {
            let result = self.group.tick(owner, now, &mut self.port);
            self.group_result(result, out);
            if self.blocked() || !self.group.active() {
                self.held.push_front(item);
                return Ok(());
            }
        }
        let server = match &item {
            Held::Join(Some(config)) => config.normalized.clone(),
            _ => None,
        };
        let result = match item {
            Held::Packet(text) => return self.packet(&text, out),
            Held::Command(text) => self.group.command(owner, now, &text, &mut self.port),
            Held::Hangup => self.group.legacy_hangup(owner, now, &mut self.port),
            Held::Check => self.group.tick(owner, now, &mut self.port),
            Held::Dial(None) | Held::Join(None) => {
                multi::Control::line(&mut self.port, "multi refused unavailable");
                Ok(())
            }
            Held::Dial(config) | Held::Join(config) => {
                let before = self.group.serial();
                let result = match server {
                    Some(server) => self.group.join(owner, now, &server, &mut self.port),
                    None => self.group.dial(owner, now, &mut self.port),
                };
                if self.group.serial() != before {
                    self.prepared = config;
                }
                result
            }
        };
        self.group_result(result, out);
        Ok(())
    }

    fn place(&mut self, out: &mut Vec<Effect>) -> Result<(), Error> {
        let id = self.group.serial();
        let started = self
            .prepared
            .take()
            .filter(|c| {
                c.multi && !self.port.loss.removed && Arc::ptr_eq(&c.profile, &self.port.profile)
            })
            .ok_or(Error::WrongState)
            .and_then(|config| {
                mo::Driver::new_with_sdp_version(self.owner, id, self.now, *config, 2)
            });
        match started {
            Ok((driver, outputs)) => {
                self.call = Some(Call {
                    id,
                    driver: Box::new(driver),
                    held: VecDeque::new(),
                });
                self.call_outputs(id, outputs, out)
            }
            Err(_) => self.dial_event(DialEvent::Ended("failed:setup".into()), out),
        }
    }

    fn dial_event(&mut self, event: DialEvent, out: &mut Vec<Effect>) -> Result<(), Error> {
        if self.group.active() {
            let result = self
                .group
                .dial_event(self.owner, self.now, event, &mut self.port);
            // Stale means that the group already closed this reservation.
            self.group_result(result, out);
        }
        Ok(())
    }

    fn call_mut(&mut self, id: Option<u64>) -> Option<&mut Call> {
        match id {
            None => self.call.as_mut(),
            Some(id) => self
                .call
                .iter_mut()
                .chain(&mut self.late)
                .find(|c| c.id == id),
        }
    }

    fn call_step(
        &mut self,
        id: Option<u64>,
        input: mo::Input<'_>,
        out: &mut Vec<Effect>,
    ) -> Result<(), Error> {
        let (owner, now) = (self.owner, self.now);
        let Some(call) = self.call_mut(id).filter(|c| !c.driver.done()) else {
            return Ok(());
        };
        let id = call.id;
        let outputs = match call.driver.step(owner, id, now, input) {
            Ok(outputs) => outputs,
            // A malformed packet of this call must not end the other one.
            Err(Error::Protocol) => Vec::new(),
            Err(error) => return Err(error),
        };
        self.call_outputs(id, outputs, out)?;
        while let Some(text) = self.call_mut(Some(id)).and_then(|c| {
            let ready = c.driver.pending().is_none() && !c.driver.awaiting_permit();
            if ready {
                c.held.pop_front()
            } else {
                None
            }
        }) {
            self.call_step(Some(id), mo::Input::Packet(&text), out)?;
        }
        self.retire_call(id);
        Ok(())
    }

    fn retire_call(&mut self, id: u64) {
        self.late.retain(|c| !c.driver.done());
        if let Some(call) = self.call.take_if(|c| c.id == id) {
            if call.driver.detached() {
                self.late.push(call);
            } else if !call.driver.done() {
                self.call = Some(call);
            }
        }
    }

    fn call_outputs(
        &mut self,
        id: u64,
        outputs: Vec<mo::Output>,
        out: &mut Vec<Effect>,
    ) -> Result<(), Error> {
        for output in outputs {
            match output {
                mo::Output::Plan { serial, plan } => {
                    self.port.jobs.push_back((Job::Call { id, serial }, plan));
                }
                mo::Output::Packet {
                    serial,
                    answer,
                    text,
                } => {
                    let outer = self.next();
                    self.packets.insert(outer, Sender::Call { id, serial });
                    out.push(Effect::Packet {
                        serial: outer,
                        answer,
                        text,
                    });
                }
                mo::Output::Inviting => {
                    let granted = !self.port.loss.removed && self.group.active();
                    self.call_step(Some(id), mo::Input::Permit(granted), out)?;
                }
                mo::Output::Report(report) => {
                    if let Some(event) = progress(report) {
                        self.dial_event(event, out)?;
                    }
                }
                mo::Output::Handoff { serial, value } => {
                    let accepted = self.group.active()
                        && !self.port.broken
                        && self
                            .group
                            .dial_event(
                                self.owner,
                                self.now,
                                DialEvent::Connected(*value),
                                &mut self.port,
                            )
                            .is_ok();
                    if accepted {
                        self.port.owned = true;
                    }
                    self.group_result(Ok(()), out);
                    let outcome = if accepted {
                        Outcome::Confirmed
                    } else {
                        Outcome::Rejected
                    };
                    self.call_step(Some(id), mo::Input::Complete { serial, outcome }, out)?;
                    if !accepted {
                        // The new call cannot live outside the group.
                        let hangup = Voice::Control(Word::Hangup);
                        let input = mo::Input::Control {
                            action: &hangup,
                            rejected: false,
                        };
                        self.call_step(Some(id), input, out)?;
                    }
                }
                mo::Output::Idle(text) => out.push(Effect::Idle(text)),
                mo::Output::Failed {
                    uncertain: false, ..
                } => {}
                mo::Output::Failed {
                    error, uncertain, ..
                } => {
                    let serial = self.next();
                    out.push(Effect::Failed {
                        serial,
                        error,
                        uncertain,
                    });
                }
            }
        }
        Ok(())
    }
}

fn progress(report: Report) -> Option<DialEvent> {
    Some(match report {
        Report::Registered | Report::Progress | Report::Active => return None,
        Report::Ringing => DialEvent::Alerting,
        Report::Ended(End::Failed(code)) => DialEvent::Ended(format!("failed:{code}")),
        Report::Fallback(Fallback::NotFullNumber) => DialEvent::Ended("failed:number".into()),
        Report::Fallback(_) => DialEvent::Ended("failed:not-registered".into()),
        Report::Ended(_) => {
            let line = report.to_string();
            DialEvent::Ended(line.strip_prefix("ended ").unwrap_or("failed").to_owned())
        }
    })
}
