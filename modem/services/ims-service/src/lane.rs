use super::*;
use client::{Action, Client, EventKind as E, Kind, Network, ResultOf, Session, Voice, SECOND};
use dispatch::{
    adapters::{sip, worker::registration::READY_RADIO_RECHECK},
    Dispatcher, Feedback,
};
use routing::{Family, Routes, Stamped};
use std::collections::VecDeque;
use std::net::Ipv6Addr;

// A local gate can decline a retransmission before the channel learns
// its dispatch key. Retire the channel still watching the earlier send
// by the exact initial ticket, before the worker starts its retry delay.
// This notice authorizes no new I/O. Unknown delivery stays fenced.
fn refused_initial(owner: Binding, epoch: Option<u64>, value: &Feedback) -> Option<Notice> {
    let Feedback::Complete {
        ticket,
        result: ResultOf::Refused,
    } = value
    else {
        return None;
    };
    (ticket.kind == Kind::Initial
        && ticket.owner == owner
        && ticket.serial != 0
        && epoch == Some(ticket.serial))
    .then(|| {
        Notice::action(
            owner,
            Output::Cancel {
                binding: owner,
                ticket: *ticket,
            },
        )
    })
}

// A response (including a normal timeout) retires the leg through
// its own input. Require the exact negative delivery and both outputs
// from this dispatch step. No completion from a different turn counts.
fn unsent_initial(
    owner: Binding,
    epoch: Option<u64>,
    key: Key,
    outputs: &[Output],
) -> Option<Notice> {
    let [Output::Declined(f), Output::Observe { binding, value }] = outputs else {
        return None;
    };
    if f.key != key
        || key.binding != owner
        || key.serial == 0
        || *binding != owner
        || f.uncertain
        || f.source != dispatch::Source::Registration
    {
        return None;
    }
    refused_initial(owner, epoch, value)
}

struct Packet {
    epoch: u64,
    text: String,
    queued: u64,
    due: u64,
}

/// A positive local receipt was written, but stdout and the private action
/// pipe can become readable in separate turns. Hold at most one unsent
/// readiness notice for the same epoch. This never grants call permission.
struct Activation {
    epoch: u64,
    deadline: u64,
    ready: Option<EarlyReady>,
}

struct EarlyReady {
    serial: Option<u64>,
    cookie: u64,
    mode: dispatch::ussi::wire::Mode,
}

impl Activation {
    fn written(value: &Feedback, epoch: Option<u64>, now: u64, until: u64) -> Option<Self> {
        match value {
            Feedback::Complete {
                ticket,
                result: ResultOf::Confirmed,
            } if ticket.kind == Kind::Confirm && now < until => Some(Self {
                epoch: epoch?,
                deadline: now.saturating_add(5 * SECOND).min(until),
                ready: None,
            }),
            _ => None,
        }
    }

    fn defer_ready(
        &mut self,
        now: u64,
        serial: Option<u64>,
        feedback: &Feedback,
    ) -> Result<bool, Error> {
        let Feedback::Ussi {
            epoch,
            event: client::WireUssi::Ready { cookie, mode },
        } = feedback
        else {
            return Ok(false);
        };
        if *epoch != self.epoch || self.ready.is_some() {
            return Err(Error::Stale);
        }
        if now >= self.deadline {
            return Err(Error::Timeout);
        }
        self.ready = Some(EarlyReady {
            serial,
            cookie: *cookie,
            mode: *mode,
        });
        Ok(true)
    }

    fn ready_deadline(&self) -> Option<u64> {
        self.ready.as_ref().map(|_| self.deadline)
    }

    /// Both registration edges can become visible in the first turn after
    /// suspend. An already waiting INVITE still has its original bound.
    /// Radio observations can reschedule a read but cannot renew that bound.
    fn finish(self, now: u64, packet: &mut Option<Packet>) -> bool {
        now >= self.deadline
            && packet
                .take_if(|p| {
                    p.epoch == self.epoch
                        && p.queued < self.deadline
                        && p.text.starts_with("INVITE ")
                })
                .is_some()
    }

    /// Take before any write. Neither an expired notice nor an ambiguous
    /// delivery can put it back into this activation.
    fn take_ready(
        &mut self,
        now: u64,
        registered: bool,
    ) -> Option<(Option<u64>, Result<Feedback, Error>)> {
        if now < self.deadline && !registered {
            return None;
        }
        let ready = self.ready.take()?;
        let result = if now >= self.deadline {
            Err(Error::Timeout)
        } else {
            Ok(Feedback::Ussi {
                epoch: self.epoch,
                event: client::WireUssi::Ready {
                    cookie: ready.cookie,
                    mode: ready.mode,
                },
            })
        };
        Some((ready.serial, result))
    }

    fn revoked(event: &E) -> bool {
        match event {
            E::Unregistered(_)
            | E::ResetUssi { .. }
            | E::Registration(Action::Unregistered { .. } | Action::Close { .. }) => true,
            E::Registration(Action::Exchange { ticket, .. }) => ticket.kind == Kind::Initial,
            E::Registration(Action::CancelExchange { ticket }) => ticket.kind == Kind::Confirm,
            _ => false,
        }
    }
}

struct ReadPlan {
    due: u64,
    failure: Option<Error>,
}

impl Packet {
    fn plan(&self, activation: Option<&Activation>, online: bool, registered: bool) -> ReadPlan {
        let mut plan = ReadPlan {
            due: self.due,
            failure: None,
        };
        if !registered && self.text.starts_with("INVITE ") {
            let waiting = activation.filter(|a| a.epoch == self.epoch);
            if let Some(wait) = waiting {
                plan.due = self.due.max(wait.deadline);
            }
            // A missing private registration falls through to the existing
            // offline 480 response. In the reverse order, the dispatcher
            // alone is already online. Never admit without the public edge.
            if online {
                plan.failure = Some(if waiting.is_some() {
                    Error::Timeout
                } else {
                    Error::Stale
                });
            }
        }
        plan
    }
}

/// Teardown may reach the MM side on either of two independent pipes
/// first. Keep only the written request's correlation, never its payload.
struct UssiRoute {
    epoch: u64,
    token: u64,
    serial: Option<u64>,
}

impl UssiRoute {
    fn terminal(&self, event: &Stamped) -> bool {
        self.serial.is_some() && self.serial == event.serial && self.terminal_token(event)
    }

    fn terminal_token(&self, event: &Stamped) -> bool {
        matches!(&event.event.kind,
            E::Ussi(client::UssiEvent::Result { token, .. }
                | client::UssiEvent::Error { token, .. }) if *token == self.token)
    }

    fn pending_final(&self, owner: Binding, queue: &VecDeque<Stamped>) -> bool {
        queue.iter().any(|e| e.final_for(owner) && self.terminal(e))
    }
}

/// Publish only a previously attributed terminal result. This bypasses
/// the stopped dispatcher entirely and cannot enter any transport port.
fn final_notice(owner: Binding, item: Stamped, ussi: &mut Option<UssiRoute>) -> Option<Notice> {
    if !item.final_for(owner) {
        return None;
    }
    if matches!(item.event.kind, E::Ussi(_)) {
        if !ussi.as_ref().is_some_and(|r| r.terminal(&item)) {
            return None;
        }
        *ussi = None;
    }
    Some(Notice::publish(item.event, item.serial, item.dial))
}

pub(super) struct Lane {
    pub owner: Binding,
    pub client: Client,
    pub dispatch: Dispatcher,
    pub now: u64,
    wall: u64,
    last_mm: u64,
    last_pipe: u64,
    last_refresh: Option<client::Ticket>,
    routes: Routes,
    ussi: Option<UssiRoute>,
    backlog: VecDeque<Stamped>,
    network: Network,
    session: Option<Session>,
    peer: Option<Ipv6Addr>,
    valid_until: u64,
    activation: Option<Activation>,
    packet: Option<Packet>,
    dial_wait: Option<u64>,
    /// The modem does not carry out its commands, see [Service::apart].
    pub(crate) apart: bool,
}

impl Lane {
    pub fn new(owner: Binding, config: Config, now: u64, floor: u64) -> Result<Self, Error> {
        Ok(Self {
            owner,
            now,
            wall: 0,
            last_mm: 0,
            last_pipe: 0,
            last_refresh: None,
            dispatch: Dispatcher::new(owner)?,
            client: Client::spawn_after(owner, now, config, floor)?,
            routes: Routes::default(),
            ussi: None,
            backlog: VecDeque::new(),
            network: Network::default(),
            session: None,
            peer: None,
            valid_until: 0,
            activation: None,
            packet: None,
            dial_wait: None,
            apart: false,
        })
    }
    pub fn ready(&self) -> bool {
        self.client.ready() && self.dispatch.active()
    }
    pub fn registered(&self) -> bool {
        self.client.registered()
            && self.dispatch.online()
            && self.client.epoch() == self.dispatch.epoch()
    }
    pub fn reader_available(&self) -> bool {
        self.dispatch.epoch().is_some() && !self.dispatch.stopped() && self.packet.is_none()
    }
    pub fn usable(&self) -> bool {
        self.registered() && self.radio_available()
    }
    fn radio_available(&self) -> bool {
        self.network.lte
            && self.now < self.valid_until
            && matches!((self.session,self.network.session),(Some(old),Some(cur)) if old.same(cur,self.peer))
    }
    pub fn drained(&self) -> bool {
        self.client.stopped()
            && self.backlog.is_empty()
            && (self.dispatch.drained() || self.dispatch.stopped())
    }
    pub fn uncertain(&self) -> impl Iterator<Item = Doubt> + '_ {
        self.client
            .uncertain_all()
            .map(|(binding, serial)| Doubt {
                key: Key { binding, serial },
                space: Space::Pipe,
                serial: self.routes.lookup(serial),
            })
            .chain(self.dispatch.uncertain_all().map(|key| Doubt {
                key,
                space: Space::Dispatch,
                serial: None,
            }))
    }
    fn advance(&mut self, now: u64) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::Stale);
        }
        self.now = now;
        self.dispatch
            .set_subscription_available(self.owner, self.radio_available())
    }
    fn request(&mut self, serial: u64, now: u64) -> Result<(), Error> {
        if serial == 0 || serial <= self.last_mm {
            return Err(Error::Stale);
        }
        self.advance(now)?;
        if !self.ready() {
            return Err(Error::WrongState);
        }
        Ok(())
    }
    fn next_pipe(&self) -> Result<u64, Error> {
        self.last_pipe.checked_add(1).ok_or(Error::TooMany)
    }
    fn written(
        &mut self,
        pipe: u64,
        serial: Option<u64>,
        family: Option<Family>,
        delivery: Delivery,
    ) -> Receipt {
        self.last_pipe = pipe;
        if let Some(mm) = serial {
            if let Some(f) = family {
                self.routes.assign(f, pipe, mm);
            }
            if delivery == Delivery::Unknown {
                self.routes.assign(Family::Unknown, pipe, mm);
            }
        }
        if delivery == Delivery::Unknown {
            // Client has already fenced this stream. Also revoke every
            // action that could otherwise escape through the adapter.
            let _ = self.interrupt();
        }
        Receipt {
            key: Key {
                binding: self.owner,
                serial: pipe,
            },
            serial,
            delivery,
        }
    }
    pub fn submit(
        &mut self,
        serial: u64,
        now: u64,
        command: Command<'_>,
    ) -> Result<Receipt, Error> {
        self.request(serial, now)?;
        let family = Family::command(&command);
        if matches!(family, Family::Dial | Family::Ussi) && !self.registered() {
            return Err(Error::WrongState);
        }
        let pipe = self.next_pipe()?;
        let ussi = match &command {
            Command::Ussi(
                client::UssiCommand::Start { token, .. }
                | client::UssiCommand::Reply { token, .. }
                | client::UssiCommand::Cancel { token, .. },
            ) => Some(UssiRoute {
                epoch: self.dispatch.epoch().ok_or(Error::Stale)?,
                token: *token,
                serial: Some(serial),
            }),
            _ => None,
        };
        let delivery = self.client.send(self.owner, pipe, now, command)?;
        if delivery == Delivery::Written && ussi.is_some() {
            self.ussi = ussi;
        }
        self.last_mm = serial;
        if matches!(family, Family::Dial) && delivery == Delivery::Written {
            self.dial_wait = Some(now.saturating_add(5 * SECOND));
        }
        Ok(self.written(
            pipe,
            Some(serial),
            (delivery == Delivery::Written).then_some(family),
            delivery,
        ))
    }
    pub fn observe(
        &mut self,
        serial: u64,
        now: u64,
        value: Observation<'_>,
    ) -> Result<Receipt, Error> {
        self.request(serial, now)?;
        let sample = match &value {
            Observation::Network(n) => Some(*n),
            Observation::Error { .. }
            | Observation::Failure { .. }
            | Observation::Removed { .. } => None,
            _ => return Err(Error::InvalidArgs),
        };
        let pipe = self.next_pipe()?;
        let delivery = self.client.observe(self.owner, pipe, now, value)?;
        self.last_mm = serial;
        if delivery == Delivery::Written {
            if let Some(sample) = sample {
                self.network = sample;
                // The same immutable owner was checked before the pipe write.
                // Any inconsistent local state must fence the slot, never
                // convert a successful write into a repeatable error.
                self.update_subscription();
                if let Some(p) = self.packet.as_mut() {
                    p.due = now;
                }
            }
        }
        Ok(self.written(pipe, Some(serial), None, delivery))
    }
    fn update_subscription(&mut self) {
        if self
            .dispatch
            .set_subscription_available(self.owner, self.radio_available())
            .is_err()
        {
            let _ = self.interrupt();
        }
    }
    fn forward(&mut self, serial: Option<u64>, value: Feedback) -> Result<Receipt, Error> {
        let pipe = self.next_pipe()?;
        let delivery = self
            .client
            .observe(self.owner, pipe, self.now, value.as_observation())?;
        if delivery == Delivery::Written {
            if let Some(wait) =
                Activation::written(&value, self.dispatch.epoch(), self.now, self.valid_until)
            {
                self.activation = Some(wait);
            }
            if let Feedback::Complete {
                result: ResultOf::Granted(g),
                ..
            } = value
            {
                self.peer = Some(g.peer);
                self.valid_until = self.now.saturating_add(u64::from(g.lifetime) * SECOND);
                self.update_subscription();
            }
        }
        Ok(self.written(pipe, serial, None, delivery))
    }
    pub fn stop(&mut self, now: u64) -> Result<(), Error> {
        self.advance(now)?;
        self.client.stop(self.owner, now)?;
        self.activation = None;
        self.dial_wait = None;
        self.packet = None;
        self.backlog
            .retain(|e| e.event.kind.cleanup() || e.final_for(self.owner));
        Ok(())
    }
    pub fn interrupt(&mut self) -> Result<(), Error> {
        self.activation = None;
        self.dial_wait = None;
        self.packet = None;
        self.backlog.retain(|e| e.event.kind.cleanup());
        self.client.interrupt(self.owner)?;
        self.dispatch.interrupt(self.owner)
    }
    fn read_plan(&self) -> Option<ReadPlan> {
        let packet = self.packet.as_ref()?;
        if self.dial_wait.is_some() {
            return None;
        }
        Some(packet.plan(
            self.activation.as_ref(),
            self.dispatch.online(),
            self.registered(),
        ))
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        [
            self.client.deadline_ns(),
            self.dispatch.deadline_ns(),
            self.read_plan().map(|plan| plan.due),
            self.activation
                .as_ref()
                .and_then(Activation::ready_deadline),
            self.dial_wait,
            (!self.backlog.is_empty()).then_some(self.now),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    pub fn input(
        &mut self,
        now: u64,
        wall: u64,
        value: Input<'_>,
        ports: &mut impl Ports,
    ) -> Result<Vec<Notice>, Error> {
        self.advance(now)?;
        if self.dispatch.stopped() {
            return Err(Error::WrongState);
        }
        self.wall = wall;
        match value {
            Input::Worker(_) | Input::Tick => Err(Error::InvalidArgs),
            Input::Packet { epoch, text } => {
                if self.dispatch.epoch() != Some(epoch) {
                    return Err(Error::Stale);
                }
                if self.packet.is_some() {
                    return Err(Error::InProgress);
                }
                if text.is_empty()
                    || text.len() > sip::MAX_HEADER.saturating_mul(2)
                    || text.contains('\0')
                {
                    return Err(Error::Protocol);
                }
                self.packet = Some(Packet {
                    epoch,
                    text: text.to_owned(),
                    queued: now,
                    due: now,
                });
                Ok(Vec::new())
            }
            _ => {
                let mut out = Vec::new();
                let rejected = match &value {
                    Input::Delivery {
                        key,
                        outcome: Outcome::Rejected,
                    } => Some(*key),
                    _ => None,
                };
                let outputs = self.dispatch.step(self.owner, now, wall, value, ports)?;
                if self.dispatch.active() && !self.dispatch.online() {
                    if let Some(close) = rejected.and_then(|key| {
                        unsent_initial(self.owner, self.dispatch.epoch(), key, &outputs)
                    }) {
                        out.push(close);
                    }
                }
                self.outputs(outputs, None, None, &mut out);
                Ok(out)
            }
        }
    }
    fn feedback(
        &mut self,
        serial: Option<u64>,
        value: Result<Feedback, Error>,
        out: &mut Vec<Notice>,
    ) {
        match value.and_then(|feedback| self.forward(serial, feedback)) {
            Ok(receipt) => out.push(Notice::receipt(receipt)),
            Err(error) => {
                out.push(Notice::failed(self.owner, serial, Stage::Feedback, error));
                // A rejected late receipt is final and stays rejected.
                // During EOF only the withdrawal completion is legal.
                if self.client.ready() && !matches!(error, Error::Stale | Error::Timeout) {
                    let _ = self.interrupt();
                }
            }
        }
    }
    fn outputs(
        &mut self,
        outputs: Vec<Output>,
        serial: Option<u64>,
        dial: Option<u64>,
        out: &mut Vec<Notice>,
    ) {
        let start = out.len();
        for output in outputs {
            match output {
                Output::Publish(event) => out.push(Notice::publish(event, serial, dial)),
                Output::Observe { binding, value } => {
                    if binding != self.owner {
                        self.feedback(serial, Err(Error::Stale), out);
                        continue;
                    }
                    if self.dispatch.online() && !self.registered() {
                        if let Some(wait) = &mut self.activation {
                            match wait.defer_ready(self.now, serial, &value) {
                                Ok(true) => continue,
                                Ok(false) => {}
                                Err(error) => {
                                    self.feedback(serial, Err(error), out);
                                    continue;
                                }
                            }
                        }
                    }
                    self.feedback(serial, Ok(value), out);
                }
                other => out.push(Notice::action(self.owner, other)),
            }
        }
        if self.dispatch.stopped() {
            let _ = self.interrupt();
            Self::filter_revoked(out, start);
        }
    }
    fn filter_revoked(out: &mut Vec<Notice>, start: usize) {
        let mut index = 0;
        out.retain(|n| {
            let keep = index < start || n.safe_after_revocation();
            index += 1;
            keep
        });
    }
    /// One client drain has already applied all private actions and public
    /// status lines to the pipe state. A later loss in that same drain
    /// supersedes a transient positive edge, even across bounded turns.
    /// Keep terminal statuses, cleanup and cancellation of submitted work.
    fn stage(&mut self, events: Vec<client::Event>) {
        debug_assert!(self.backlog.is_empty());
        let mut lost = None;
        let mut inactive = false;
        let mut released = false;
        let mut cancelled = None;
        for event in events.into_iter().rev() {
            match &event.kind {
                E::Unregistered(_) => inactive = true,
                E::Registered | E::Ussi(client::UssiEvent::Ready { .. }) if inactive => continue,
                E::Registration(action) => match action {
                    Action::Unregistered { epoch, .. } | Action::Close { epoch, .. } => {
                        lost = Some(*epoch)
                    }
                    Action::Registered { epoch } | Action::Subscribe { epoch }
                        if lost == Some(*epoch) =>
                    {
                        continue
                    }
                    Action::Lease(client::Lease::Release) => released = true,
                    Action::Lease(client::Lease::Exchange | client::Lease::Radio) if released => {
                        continue
                    }
                    Action::CancelExchange { ticket } if ticket.kind == Kind::Refresh => {
                        cancelled = Some(*ticket);
                        // Client suppresses a ticket already expired when read.
                        // A cancel for such an unseen refresh has no backend
                        // owner. A previously dispatched ticket must go through.
                        if self.last_refresh != Some(*ticket) {
                            continue;
                        }
                    }
                    Action::Exchange { ticket, .. } if cancelled == Some(*ticket) => continue,
                    _ => {}
                },
                _ => {}
            }
            self.backlog.push_front(self.routes.stamp(event));
        }
    }
    // The local dialog owner confirms Lost during ResetUssi. An earlier
    // public unregistration is equally definitive. Do not write a report
    // back to a revoked epoch or treat local loss as a delivery receipt.
    fn ussi_lost(&mut self, out: &mut Vec<Notice>) {
        if let Some(route) = &mut self.ussi {
            // A private reset can be read before the matching public final
            // in the same drain. Do not invent Lost ahead of that result.
            if route.pending_final(self.owner, &self.backlog) {
                return;
            }
            if let Some(serial) = route.serial.take() {
                out.push(Notice {
                    binding: self.owner,
                    serial: Some(serial),
                    operation: None,
                    kind: NoticeKind::Ussi(client::UssiEvent::Error {
                        token: route.token,
                        reason: client::UssiReason::Lost,
                    }),
                });
            }
        }
    }

    fn worker(&mut self, stamped: Stamped, ports: &mut impl Ports, out: &mut Vec<Notice>) {
        // A reset on a previous turn may already have published Lost. A
        // delayed line for that token cannot complete the same request twice.
        if self
            .ussi
            .as_ref()
            .is_some_and(|r| r.serial.is_none() && r.terminal_token(&stamped))
        {
            return;
        }
        if self.dispatch.stopped() && stamped.final_for(self.owner) {
            if let Some(notice) = final_notice(self.owner, stamped, &mut self.ussi) {
                out.push(notice);
            }
            return;
        }
        let Stamped {
            event,
            serial,
            dial,
        } = stamped;
        if self.dispatch.stopped() {
            match event.kind {
                E::Fault(_) | E::Exited { .. } | E::Unregistered(_) => {
                    out.push(Notice::publish(event, serial, dial))
                }
                E::Registration(Action::Exchange { ticket, .. })
                    if ticket.kind == Kind::Withdraw =>
                {
                    // Revoked before dispatch. Answer the unsent withdrawal
                    // locally so the worker can finish its marker and exit.
                    let value = Feedback::Complete {
                        ticket,
                        result: ResultOf::Refused,
                    };
                    match self.forward(None, value) {
                        Ok(r) => out.push(Notice::receipt(r)),
                        Err(e) => out.push(Notice::failed(self.owner, None, Stage::Feedback, e)),
                    }
                }
                E::Registration(Action::Lease(client::Lease::Release)) => out.push(Notice::action(
                    self.owner,
                    Output::Lease {
                        binding: self.owner,
                        lease: client::Lease::Release,
                    },
                )),
                _ => {}
            }
            return;
        }
        if Activation::revoked(&event.kind) {
            self.activation = None;
        }
        let resetting = matches!(event.kind, E::ResetUssi { .. });
        match &event.kind {
            E::Unregistered(_) => {
                if self
                    .ussi
                    .as_ref()
                    .is_some_and(|route| self.dispatch.epoch() == Some(route.epoch))
                {
                    self.ussi_lost(out);
                }
            }
            E::Ussi(
                client::UssiEvent::Error { token, .. }
                | client::UssiEvent::Result { token, .. }
                | client::UssiEvent::Invalid { token },
            ) if self
                .ussi
                .as_ref()
                .is_some_and(|route| route.token == *token && route.serial == serial) =>
            {
                self.ussi = None;
            }
            E::Voice {
                action: Voice::Dial { .. },
                ..
            }
            | E::Outgoing { .. } => self.dial_wait = None,
            E::Registration(Action::Exchange {
                ticket,
                deadline_ns,
                ..
            }) if ticket.kind == Kind::Refresh => {
                // Backlog time counts towards the same absolute deadline.
                if *deadline_ns <= self.now {
                    return;
                }
                self.last_refresh = Some(*ticket);
            }
            E::Registration(Action::Exchange {
                ticket, session, ..
            }) if ticket.kind == Kind::Initial => {
                self.session = Some(*session);
                self.peer = None;
                self.valid_until = 0;
            }
            E::Registration(Action::Close { .. }) => {
                self.session = None;
                self.peer = None;
                self.valid_until = 0;
                if self.packet.take().is_some() {
                    out.push(Notice::failed(
                        self.owner,
                        None,
                        Stage::Reader,
                        Error::Stale,
                    ));
                }
            }
            E::Registration(Action::Unregistered { .. }) => {
                if let Some(packet) = &mut self.packet {
                    packet.due = self.now;
                }
            }
            _ => {}
        }
        // Ownership comes from the reader's actual queue. Matching timestamps
        // alone cannot pair a response with a command. Keep the original FIFO
        // position whenever a newer worker event or a radio gate takes priority.
        let candidate = self
            .packet
            .as_ref()
            .filter(|packet| {
                self.backlog.is_empty()
                    && self.dial_wait.is_none()
                    && packet.due <= self.now
                    && self.usable()
            })
            .map(|packet| (packet.epoch, packet.text.as_str()));
        match self
            .dispatch
            .step_worker(self.owner, self.now, self.wall, event, candidate, ports)
        {
            Ok((mut outputs, consumed)) => {
                if consumed {
                    self.packet = None;
                }
                if resetting {
                    outputs.retain(|output| {
                        if let Output::Observe {
                            binding,
                            value:
                                Feedback::Ussi {
                                    epoch,
                                    event:
                                        client::WireUssi::Error {
                                            token,
                                            reason: dispatch::ussi::wire::Reason::Lost,
                                        },
                                },
                        } = output
                        {
                            if *binding == self.owner
                                && self.ussi.as_ref().is_some_and(|route| {
                                    route.epoch == *epoch && route.token == *token
                                })
                            {
                                self.ussi_lost(out);
                            } else {
                                out.push(Notice::failed(
                                    self.owner,
                                    None,
                                    Stage::Feedback,
                                    Error::Stale,
                                ));
                            }
                            return false;
                        }
                        true
                    });
                }
                self.outputs(outputs, serial, dial, out);
            }
            Err(error) => {
                out.push(Notice::failed(self.owner, serial, Stage::Worker, error));
                if !matches!(error, Error::Stale | Error::Timeout) {
                    let _ = self.interrupt();
                }
            }
        }
    }
    fn read(&mut self, ports: &mut impl Ports, out: &mut Vec<Notice>) {
        if !self.backlog.is_empty() {
            return;
        }
        let registered = self.registered();
        let ready = self
            .activation
            .as_mut()
            .and_then(|a| a.take_ready(self.now, registered));
        if registered
            && self
                .activation
                .take()
                .is_some_and(|wait| wait.finish(self.now, &mut self.packet))
        {
            out.push(Notice::failed(
                self.owner,
                None,
                Stage::Reader,
                Error::Timeout,
            ));
        }
        if let Some((serial, result)) = ready {
            self.feedback(serial, result, out);
        }
        let Some(plan) = self.read_plan() else { return };
        if plan.due > self.now {
            return;
        }
        if let Some(error) = plan.failure {
            self.packet = None;
            out.push(Notice::failed(self.owner, None, Stage::Reader, error));
            return;
        }
        if self.dispatch.online() && !self.radio_available() {
            // Keep the accepted packet queued, without repeated reads from a
            // level-triggered transport while the bearer is temporarily down.
            if let Some(p) = &mut self.packet {
                p.due = self.now.saturating_add(READY_RADIO_RECHECK);
            }
            return;
        }
        if let Some(packet) = self.packet.take() {
            let input = Input::Packet {
                epoch: packet.epoch,
                text: &packet.text,
            };
            match self
                .dispatch
                .step(self.owner, self.now, self.wall, input, ports)
            {
                Ok(outputs) => self.outputs(outputs, None, None, out),
                Err(error) => out.push(Notice::failed(self.owner, None, Stage::Reader, error)),
            }
        }
    }
    pub fn step(&mut self, now: u64, wall: u64, ports: &mut impl Ports, out: &mut Vec<Notice>) {
        if self.drained() {
            return;
        }
        if let Err(error) = self.advance(now) {
            out.push(Notice::failed(self.owner, None, Stage::Clock, error));
            return;
        }
        let start = out.len();
        self.wall = wall;
        if self.backlog.is_empty() && !self.client.stopped() {
            match self.client.step(self.owner, now) {
                Ok(events) => {
                    // A fault later in a single pipe drain revokes that
                    // entire batch before any synchronous port is entered.
                    if self.client.pending_fault() {
                        // The public queue hit its read budget. Freeze every
                        // backend immediately, leaving only the client's
                        // terminal snapshot for the next bounded drain.
                        self.activation = None;
                        self.dial_wait = None;
                        self.packet = None;
                        let _ = self.dispatch.interrupt(self.owner);
                    } else if events
                        .iter()
                        .any(|e| matches!(e.kind, E::Fault(_) | E::Exited { planned: false, .. }))
                    {
                        let _ = self.interrupt();
                    }
                    self.stage(events);
                }
                Err(error) => {
                    out.push(Notice::failed(self.owner, None, Stage::Client, error));
                    let _ = self.interrupt();
                }
            }
        }
        for _ in 0..EVENTS_PER_SLOT {
            let Some(event) = self.backlog.pop_front() else {
                break;
            };
            self.worker(event, ports, out);
        }
        if self.dial_wait.is_some_and(|t| t <= now) && self.backlog.is_empty() {
            out.push(Notice::failed(
                self.owner,
                None,
                Stage::Worker,
                Error::Timeout,
            ));
            let _ = self.interrupt();
        }
        if self.dispatch.deadline_ns().is_some_and(|t| t <= now) {
            match self
                .dispatch
                .step(self.owner, now, wall, Input::Tick, ports)
            {
                Ok(outputs) => self.outputs(outputs, None, None, out),
                Err(error) => {
                    out.push(Notice::failed(self.owner, None, Stage::Timer, error));
                    let _ = self.interrupt();
                }
            }
        }
        self.read(ports, out);
        if self.dispatch.stopped() {
            Self::filter_revoked(out, start);
        }
    }
}

#[cfg(test)]
#[path = "../tests/admission/mod.rs"]
mod admission;

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use client::{CallEvent, Event, Fallback, LegKey, LegState, UssiEvent};

    fn owner(slot: Slot) -> Binding {
        Binding {
            slot,
            generation: 7,
        }
    }

    #[test]
    fn release_requires_the_unsent_key_and_feedback_from_one_step() {
        let binding = owner(Slot::Two);
        let other = owner(Slot::One);
        let key = Key { binding, serial: 8 };
        let ticket = client::Ticket {
            owner: binding,
            serial: 2,
            kind: Kind::Initial,
        };
        let failed = dispatch::Failure {
            key,
            source: dispatch::Source::Registration,
            error: Error::Rejected,
            uncertain: false,
        };
        let result = |b| Output::Observe {
            binding: b,
            value: Feedback::Complete {
                ticket,
                result: ResultOf::Refused,
            },
        };
        let recover = |events: &[Output]| unsent_initial(binding, Some(2), key, events).is_some();
        assert!(recover(&[Output::Declined(failed), result(binding)]));
        assert!(!recover(&[result(binding)]));
        assert!(!recover(&[Output::Declined(failed)]));
        assert!(!recover(&[Output::Declined(failed), result(other)]));
        assert!(!recover(&[result(binding), Output::Declined(failed)]));
        for failure in [
            dispatch::Failure {
                uncertain: true,
                ..failed
            },
            dispatch::Failure {
                source: dispatch::Source::Control,
                ..failed
            },
            dispatch::Failure {
                key: Key {
                    binding: other,
                    ..key
                },
                ..failed
            },
            dispatch::Failure {
                key: Key { serial: 9, ..key },
                ..failed
            },
        ] {
            assert!(!recover(&[Output::Declined(failure), result(binding)]));
        }
    }

    #[test]
    fn only_a_definitive_current_initial_refusal_releases_the_watch() {
        for binding in [owner(Slot::One), owner(Slot::Two)] {
            let ticket = client::Ticket {
                owner: binding,
                serial: 3,
                kind: Kind::Initial,
            };
            let value = Feedback::Complete {
                ticket,
                result: ResultOf::Refused,
            };
            let notice = refused_initial(binding, Some(3), &value).unwrap();
            assert!(notice.serial.is_none() && notice.operation.is_none());
            assert!(matches!(notice.kind, NoticeKind::Action(Output::Cancel {
                binding: b, ticket: t
            }) if b == binding && t == ticket));
            for other in [
                owner(Slot::One),
                owner(Slot::Two),
                Binding {
                    generation: 8,
                    ..binding
                },
            ] {
                if other != binding {
                    assert!(refused_initial(other, Some(3), &value).is_none());
                }
            }
            for epoch in [None, Some(0), Some(2), Some(4)] {
                assert!(refused_initial(binding, epoch, &value).is_none());
            }
            for kind in [Kind::Confirm, Kind::Refresh, Kind::Withdraw] {
                let other = Feedback::Complete {
                    ticket: client::Ticket { kind, ..ticket },
                    result: ResultOf::Refused,
                };
                assert!(refused_initial(binding, Some(3), &other).is_none());
            }
            for result in [ResultOf::Unknown, ResultOf::Confirmed, ResultOf::Withdrawn] {
                let other = Feedback::Complete { ticket, result };
                assert!(refused_initial(binding, Some(3), &other).is_none());
            }
        }
    }

    fn line(binding: Binding, serial: Option<u64>, kind: E) -> Event {
        Event {
            binding,
            serial,
            kind,
        }
    }

    fn ended() -> E {
        E::Outgoing {
            dial: 4,
            event: CallEvent::Ended("declined".into()),
        }
    }

    #[test]
    fn both_local_serials_are_stamped_before_a_family_is_reused() {
        for slot in Slot::ALL {
            let b = owner(slot);
            let mut routes = Routes::default();
            routes.assign(Family::Dial, 4, 101);
            routes.assign(Family::Control, 9, 108);
            let final_item = routes.stamp(line(b, Some(9), ended()));
            routes.assign(Family::Dial, 14, 111);
            routes.assign(Family::Control, 19, 118);
            assert!(!routes.stamp(line(b, Some(9), ended())).final_for(b));
            let mut out = vec![final_notice(b, final_item, &mut None).unwrap()];
            Lane::filter_revoked(&mut out, 0);
            assert!(matches!(out.as_slice(), [Notice {
                binding, serial: Some(108), operation: None,
                kind: NoticeKind::Voice(E::Outgoing {
                    dial: 101, event: CallEvent::Ended(reason)
                })
            }] if *binding == b && reason == "declined"));
            // Same numeric keys are possible on the successor.
            let newer = Binding { generation: 8, ..b };
            routes.assign(Family::Dial, 4, 101);
            assert!(
                final_notice(newer, routes.stamp(line(b, Some(4), ended())), &mut None).is_none()
            );
            assert!(
                final_notice(b, routes.stamp(line(newer, Some(4), ended())), &mut None).is_none()
            );
        }
    }

    #[test]
    fn withdrawal_keeps_results_and_discards_new_authority_in_order() {
        for slot in Slot::ALL {
            let b = owner(slot);
            let leg = LegKey {
                position: 1,
                serial: 40,
            };
            let mut out = vec![Notice::publish(line(b, None, E::Ready), None, None)];
            for kind in [
                E::Registered,
                E::Incoming(None),
                E::Active,
                E::Ended("busy".into()),
                E::Outgoing {
                    dial: 4,
                    event: CallEvent::Fallback(Fallback::NotRegistered),
                },
                E::Leg {
                    key: leg,
                    state: LegState::Waiting,
                    detail: None,
                },
                E::Leg {
                    key: leg,
                    state: LegState::Ended,
                    detail: None,
                },
                E::MultiDone,
                E::Fault(client::Fault::ChannelClosed),
                E::Exited {
                    code: Some(0),
                    signal: None,
                    planned: false,
                },
            ] {
                out.push(Notice::publish(line(b, None, kind), None, Some(101)));
            }
            Lane::filter_revoked(&mut out, 1);
            assert_eq!(out.len(), 6);
            assert!(matches!(out[0].kind, NoticeKind::Publish(E::Ready)));
            assert!(matches!(&out[1].kind, NoticeKind::Voice(E::Ended(s)) if s == "busy"));
            assert!(
                matches!(out[2].kind, NoticeKind::Voice(E::Leg { key, state: LegState::Ended, .. }) if key == leg)
            );
            assert!(matches!(out[3].kind, NoticeKind::Voice(E::MultiDone)));
            assert!(matches!(out[4].kind, NoticeKind::Withdraw(E::Fault(_))));
            assert!(matches!(
                out[5].kind,
                NoticeKind::Withdraw(E::Exited { .. })
            ));
        }
    }

    #[test]
    fn private_reset_cannot_supersede_or_duplicate_a_matching_public_ussi_final() {
        let b = owner(Slot::One);
        let mut routes = Routes::default();
        routes.assign(Family::Ussi, 7, 101);
        let response = |binding, token| {
            routes.stamp(line(
                binding,
                Some(7),
                E::Ussi(UssiEvent::Result {
                    token,
                    text: "ok".into(),
                }),
            ))
        };
        let mut route = Some(UssiRoute {
            epoch: 1,
            token: 22,
            serial: Some(101),
        });
        for unrelated in [
            response(owner(Slot::Two), 22),
            response(Binding { generation: 8, ..b }, 22),
            response(b, 23),
        ] {
            assert!(final_notice(b, unrelated, &mut route).is_none());
            assert!(route.is_some());
        }
        let mut queue = VecDeque::from([response(b, 22)]);
        assert!(route.as_ref().unwrap().pending_final(b, &queue));
        let lost = UssiRoute {
            epoch: 1,
            token: 22,
            serial: None,
        };
        assert!(lost.terminal_token(&queue[0]) && !lost.pending_final(b, &queue));
        let final_status = final_notice(b, queue.pop_front().unwrap(), &mut route).unwrap();
        assert!(final_status.safe_after_revocation());
        assert!(matches!(
            final_status.kind,
            NoticeKind::Ussi(UssiEvent::Result { token: 22, .. })
        ));
        assert!(final_notice(b, response(b, 22), &mut route).is_none());
        let late = Notice::publish(
            line(
                b,
                Some(7),
                E::Ussi(UssiEvent::Need {
                    token: 22,
                    text: "continue".into(),
                }),
            ),
            Some(101),
            None,
        );
        assert!(!late.safe_after_revocation());
    }
}
